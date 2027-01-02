// crates/locaility-server/src/control/review_fixes_tests.rs
//! TDD regression tests for the 8 Critical and Important findings from the
//! whole-branch code review (`feat/dynamic-auto-harness-router`).

use std::fs;
use std::path::Path;

use serde_json::json;

use super::api_tests::{post_json, start_fixture};
use crate::bandit_joint::rank_joint_arms;
use crate::config::Config;
use crate::harness::auto_select::AutoHarnessIntent;
use crate::harness::intel_sync::{
    apply_feed_refresh_with_reader, load_verified_harness_intel, read_harness_intel_meta,
    write_verified_harness_intel, HarnessIntelBundle, UPSTREAM_HARNESS_ATTR,
};
#[cfg(unix)]
use crate::harness::runner::{run_harness, RunHarnessOpts};
use crate::harness::{load_harnesses, wire, GraveyardEntry, HarnessEntry};
use crate::profiles::model_intel::{
    compute_top_model_challenger, read_model_intel_meta, write_verified_model_intel,
    ModelIntelBundle, ModelIntelEntry,
};
use crate::profiles::model_intel_sources::{merge_hf_sizing_json, merge_llm_value_rankings_json};
use crate::scorecard::fingerprint::build_node_fingerprints;
#[cfg(unix)]
use crate::scorecard::harness_store::get_harness_scorecard;
use crate::scorecard::harness_store::{record_harness_outcome, HarnessScorecardKey};
use crate::scorecard::store::open_readwrite;
use crate::selector::{SlotSnapshot, Tier};

fn touch_script(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body.as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn review_fix_1_offline_weekly_sync_preserves_cached_graveyard_and_does_not_stamp_meta_fresh() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-revfix-1-offline-sync");

    // Seed verified caches at epoch 1_700_000_000 with an active remote graveyard flag.
    write_verified_harness_intel(
        &dir,
        &HarnessIntelBundle {
            schema_version: 1,
            fetched_at_epoch: 1_700_000_000,
            attribution: UPSTREAM_HARNESS_ATTR.to_string(),
            graveyard_updates: vec![GraveyardEntry {
                id: "goose".to_string(),
                aliases: vec![],
                github_id: None,
                status: "integrity_flagged".to_string(),
                reason: "Remote integrity alert".to_string(),
                replacement_id: Some("opencode".to_string()),
            }],
            ..HarnessIntelBundle::default()
        },
    )
    .unwrap();
    let mut m_seed = ModelIntelBundle {
        schema_version: 1,
        fetched_at_epoch: 1_700_000_000,
        ..ModelIntelBundle::default()
    };
    m_seed.models.insert(
        "qwen3-coder".to_string(),
        ModelIntelEntry {
            canonical_id: "qwen3-coder".to_string(),
            quality_coding: Some(85.0),
            ..ModelIntelEntry::default()
        },
    );
    write_verified_model_intel(&dir, &m_seed).unwrap();

    // Simulate all HTTP feeds failing while machine is offline at epoch 1_710_000_000!
    let _ = apply_feed_refresh_with_reader(&dir, 1_710_000_000, |_url, _cap, _tok, _trust| {
        Err("network unreachable".to_string())
    });

    // Existing graveyard update MUST survive (not wiped by empty {}), and meta timestamps MUST NOT jump to 1_710_000_000!
    let h_after = load_verified_harness_intel(&dir).expect("harness_intel preserved");
    assert_eq!(
        h_after.graveyard_updates.len(),
        1,
        "offline refresh wiped remote graveyard_updates!"
    );
    assert_eq!(h_after.graveyard_updates[0].id, "goose");
    assert_eq!(
        read_harness_intel_meta(&dir).unwrap().synced_at_epoch,
        1_700_000_000,
        "failed offline refresh must not stamp harness_intel.meta.json fresh for 7 days"
    );
    assert_eq!(
        read_model_intel_meta(&dir).unwrap().synced_at_epoch,
        1_700_000_000,
        "failed offline refresh must not stamp model_intel.meta.json fresh for 7 days"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
#[cfg(unix)]
async fn review_fix_2_stage2_install_uses_augmented_user_path_for_user_space_binaries() {
    let fx = start_fixture(
        "revfix-2-stage2-path",
        Some(json!({
            "gateway": {
                "host": "127.0.0.1",
                "port": 29892,
                "admin_token_env": "LOCAILITY_TEST_REVFIX2_UNSET_TOKEN"
            }
        })),
        None,
    )
    .await;

    // Place a temporary helper binary exclusively in ~/.local/bin (which headless systemd daemons omit from PATH),
    // and strip ~/.local/bin from PATH inside the install_cmd subshell (`PATH=/bin:/usr/bin`) UNLESS the runner
    // prepends augmented_user_path OR we test with an isolated HOME-like user bin!
    // Even better: check the actual PATH visible inside Stage 2 install_cmd!
    let path_dump = fx.dir.join("stage2_path.txt");
    let dropins = fx.dir.join("harnesses.d");
    fs::create_dir_all(&dropins).unwrap();
    fs::write(
        dropins.join("stage2.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [{
                "id": "stage2-probe",
                "footprint": "test",
                "fit": "test",
                "binaries": ["sh"],
                "prereqs": [],
                "install_cmd": format!("printf '%s' \"$PATH\" > '{}'", path_dump.display()),
                "config_path": fx.dir.join("stage2.env").to_str().unwrap(),
                "wire_strategy": "env_profile",
                "run_template": "sh -c {prompt}",
                "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": false, "skills": false, "mcp": false, "custom_agents": false, "weak_tool_call_fallback": true}
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    // Verify with an empty/minimal process PATH override helper or verify `.local/bin` & `.cargo/bin` are injected even if absent!
    let home = crate::runtime::expand_home("~");
    let expected_cargo = home.join(".cargo/bin").display().to_string();
    let expected_go = home.join("go/bin").display().to_string();

    let (st, body) = post_json(
        &fx.base_url,
        "/admin/control/system",
        &json!({"action": "harness_install", "harness": "stage2-probe", "dry_run": false}),
    )
    .await;
    assert_eq!(st, 200, "install failed: {body}");
    let observed_path = fs::read_to_string(&path_dump).unwrap();
    assert!(
        observed_path.contains(&expected_cargo) && observed_path.contains(&expected_go),
        "Stage 2 install_cmd PATH missed user-space dirs (.cargo/bin, go/bin): {observed_path}"
    );
}

#[test]
fn review_fix_3_merge_hf_sizing_parses_single_object_safetensors_and_enables_top_model_challenger()
{
    let mut bundle = ModelIntelBundle {
        schema_version: 1,
        fetched_at_epoch: 1_780_000_000,
        ..ModelIntelBundle::default()
    };

    // Real Hugging Face `/api/models/{repo}` response is a SINGLE JSON object with `safetensors.total`!
    let real_hf_obj = json!({
        "id": "Qwen/Qwen3-14B-Instruct",
        "modelId": "Qwen/Qwen3-14B-Instruct",
        "safetensors": {
            "parameters": {"BF16": 14_770_000_000_u64},
            "total": 14_770_000_000_u64
        }
    });
    merge_hf_sizing_json(&mut bundle, &real_hf_obj, 1_780_000_000);

    // Merge coding quality rankings (which provide hf_repo_id + coding_index, without param_count_b).
    merge_llm_value_rankings_json(
        &mut bundle,
        &json!({
            "models": [
                {"id": "qwen/qwen3-14b-instruct", "hf_repo": "Qwen/Qwen3-14B-Instruct", "coding_index": 89.0},
                {"id": "qwen/qwen3-8b-instruct", "hf_repo": "Qwen/Qwen3-8B-Instruct", "coding_index": 72.0}
            ]
        }),
        1_780_000_000,
    );

    let entry = bundle
        .models
        .values()
        .find(|e| e.hf_repo_id.as_deref() == Some("Qwen/Qwen3-14B-Instruct"))
        .expect("HF single-object entry must be merged");
    assert!(
        entry.param_count_b.unwrap_or(0.0) > 14.0,
        "expected param_count_b ~14.77 from safetensors.total, got {:?}",
        entry.param_count_b
    );

    // Verify top_model_challenger works on real feeds (including name-based param_count_b fallback!).
    let cfg = Config::from_value(&json!({
        "models": {
            "qwen3-8b": {
                "source": "Qwen/Qwen3-8B-Instruct",
                "params_b": 8.0,
                "memory_gib": 6.0,
                "roles": ["code"]
            }
        }
    }))
    .unwrap();
    let challenger = compute_top_model_challenger(&bundle, &cfg, 24.0)
        .expect("expected top_model_challenger for 14B upgrade fitting in 24 GiB");
    assert_eq!(challenger.hf_repo_id, "Qwen/Qwen3-14B-Instruct");
}

#[test]
#[cfg(unix)]
fn review_fix_4_runner_records_remote_worker_scorecard_with_matching_per_node_fingerprint() {
    let _env = crate::kit::test_env::lock_env();
    let dir = crate::kit::test_env::unique_temp_dir("locaility-revfix-4-remote-fp");
    let _ = fs::remove_dir_all(&dir);
    let bin_dir = dir.join("bin");
    let dropins = dir.join("harnesses.d");
    fs::create_dir_all(&dropins).unwrap();

    touch_script(&bin_dir.join("remote-cli"), "#!/bin/sh\nexit 0\n");
    let env_p = dir.join("cecli.env");
    fs::write(
        dropins.join("remote.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [{
                "id": "cecli",
                "tier": "recommended",
                "footprint": "test",
                "fit": "test",
                "binaries": ["remote-cli"],
                "extra_dirs": [bin_dir.to_str().unwrap()],
                "config_path": env_p.to_str().unwrap(),
                "wire_strategy": "env_profile",
                "run_template": "remote-cli {model} {prompt}",
                "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": true, "skills": false, "mcp": false, "custom_agents": false, "weak_tool_call_fallback": true}
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    // Local slot is GPU 8 GiB (too small for 14B), remote worker-3900x is CPU 32 GiB (fits 14B!).
    let cfg_val = json!({
        "runtime": "static",
        "gateway": {"host": "127.0.0.1", "port": 29893},
        "harness": {"id": "auto"},
        "slots": [
            {"name": "local-gpu", "node": "local", "device": "gpu", "memory_gib": 8.0},
            {"name": "worker-cpu", "node": "worker-3900x", "device": "cpu", "memory_gib": 32.0}
        ],
        "models": {
            "qwen3-14b": {"params_b": 14.0, "memory_gib": 12.0, "roles": ["code"]}
        }
    });
    fs::write(dir.join("config.json"), cfg_val.to_string()).unwrap();
    let entries = load_harnesses(&dir).unwrap();
    wire::sync_harness_config(
        entries.iter().find(|e| e.id == "cecli").unwrap(),
        &cfg_val,
        false,
    )
    .unwrap();

    let rep = run_harness(
        &dir,
        &RunHarnessOpts {
            harness: Some("auto".into()),
            prompt: "fix parser bug".into(),
            ..RunHarnessOpts::default()
        },
    )
    .unwrap();
    assert_eq!(rep.selected_node, "worker-3900x");

    // Verify scorecard was written under worker-3900x's OWN node fingerprint (matching bandit_joint)!
    let parsed = Config::from_value(&cfg_val).unwrap();
    let slots = vec![
        SlotSnapshot {
            name: "local-gpu".into(),
            node: "local".into(),
            device: "gpu".into(),
            memory_gib: 8.0,
            node_healthy: true,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "worker-cpu".into(),
            node: "worker-3900x".into(),
            device: "cpu".into(),
            memory_gib: 32.0,
            node_healthy: true,
            ..SlotSnapshot::default()
        },
    ];
    let node_fps = build_node_fingerprints(&parsed, &slots, None);
    let worker_fp = node_fps.get("worker-3900x").unwrap();
    let local_fp = node_fps.get("local").unwrap();
    assert_ne!(
        worker_fp, local_fp,
        "local GPU and remote CPU fingerprints must differ"
    );

    let conn = open_readwrite(&dir).unwrap();
    let card = get_harness_scorecard(
        &conn,
        &HarnessScorecardKey::new("worker-3900x", worker_fp, "qwen3-14b", "cecli", Tier::Large),
    )
    .unwrap();
    assert!(
        card.is_some(),
        "runner wrote remote scorecard under local_fp instead of worker_fp!"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn review_fix_5_rank_joint_arms_hashes_per_arm_seed_without_slice_order_bias() {
    let dir = std::env::temp_dir().join("locaility-revfix-5-seed");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let cfg = Config::from_value(&json!({
        "models": {"qwen3-coder": {"params_b": 30.0, "memory_gib": 18.0, "roles": ["code"]}}
    }))
    .unwrap();
    let slots = vec![SlotSnapshot {
        name: "slot1".into(),
        node: "local".into(),
        device: "gpu".into(),
        memory_gib: 24.0,
        node_healthy: true,
        ..SlotSnapshot::default()
    }];

    let mk = |id: &str| -> HarnessEntry {
        serde_json::from_value(json!({
            "id": id,
            "tier": "verified",
            "footprint": "test",
            "fit": "test",
            "config_path": "~/.config/test.env",
            "run_template": format!("{id} {{model}} {{prompt}}"),
            "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": true, "skills": true, "mcp": true, "custom_agents": false, "weak_tool_call_fallback": true}
        }))
        .unwrap()
    };
    let h_a = mk("alpha-cli");
    let h_b = mk("zeta-cli");

    let r1 = rank_joint_arms(
        &cfg,
        &slots,
        &[h_a.clone(), h_b.clone()],
        &dir,
        AutoHarnessIntent::Build,
        Tier::Large,
        Some("code"),
        false,
        Some(0x5eed_cafe),
    );
    let r2 = rank_joint_arms(
        &cfg,
        &slots,
        &[h_b, h_a],
        &dir,
        AutoHarnessIntent::Build,
        Tier::Large,
        Some("code"),
        false,
        Some(0x5eed_cafe),
    );

    let a1 = r1.iter().find(|x| x.harness == "alpha-cli").unwrap();
    let a2 = r2.iter().find(|x| x.harness == "alpha-cli").unwrap();
    assert!(
        (a1.sampled_p_success - a2.sampled_p_success).abs() < 1e-9,
        "arm sampled_p_success depended on slice iteration order: {} vs {}",
        a1.sampled_p_success,
        a2.sampled_p_success
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn review_fix_6_joint_router_prices_ewma_wh_electricity_cost() {
    let dir = std::env::temp_dir().join("locaility-revfix-6-wh");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let cfg_val = json!({
        "energy": {"enabled": true, "cost_per_kwh": 0.50},
        "slots": [{"name": "slot1", "node": "local", "device": "gpu", "memory_gib": 24.0}],
        "models": {"qwen3-coder": {"params_b": 30.0, "memory_gib": 18.0, "roles": ["code"]}}
    });
    fs::write(dir.join("config.json"), cfg_val.to_string()).unwrap();
    let mut cfg = Config::from_value(&cfg_val).unwrap();
    cfg.source_path = Some(dir.join("config.json"));
    let slots = vec![SlotSnapshot {
        name: "slot1".into(),
        node: "local".into(),
        device: "gpu".into(),
        memory_gib: 24.0,
        node_healthy: true,
        ..SlotSnapshot::default()
    }];
    let fps = build_node_fingerprints(&cfg, &slots, None);
    let fp = fps.get("local").unwrap();

    let mk = |id: &str| -> HarnessEntry {
        serde_json::from_value(json!({
            "id": id,
            "tier": "verified",
            "footprint": "test",
            "fit": "test",
            "config_path": "~/.config/test.env",
            "run_template": format!("{id} {{model}} {{prompt}}"),
            "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": true, "skills": true, "mcp": true, "custom_agents": false, "weak_tool_call_fallback": true}
        }))
        .unwrap()
    };
    let frugal = mk("frugal-cli");
    let hungry = mk("hungry-cli");

    let conn = open_readwrite(&dir).unwrap();
    record_harness_outcome(
        &conn,
        &HarnessScorecardKey::new("local", fp, "qwen3-coder", "frugal-cli", Tier::Large),
        true,
        false,
        Some(1000.0),
        Some(80.0),
        Some(0.2),
        1.0,
    )
    .unwrap();
    record_harness_outcome(
        &conn,
        &HarnessScorecardKey::new("local", fp, "qwen3-coder", "hungry-cli", Tier::Large),
        true,
        false,
        Some(1000.0),
        Some(80.0),
        Some(120.0),
        1.0,
    )
    .unwrap();

    let ranked = rank_joint_arms(
        &cfg,
        &slots,
        &[hungry, frugal],
        &dir,
        AutoHarnessIntent::Build,
        Tier::Large,
        Some("code"),
        false,
        Some(42),
    );
    let c_frugal = ranked.iter().find(|x| x.harness == "frugal-cli").unwrap();
    let c_hungry = ranked.iter().find(|x| x.harness == "hungry-cli").unwrap();
    assert!(
        c_hungry.expected_cost_usd > c_frugal.expected_cost_usd + 0.02,
        "expected 120 Wh arm (${}) to include electricity cost above 0.2 Wh arm (${})",
        c_hungry.expected_cost_usd,
        c_frugal.expected_cost_usd
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn review_fix_7_router_decide_honors_pinned_harness_in_config() {
    let fx = start_fixture(
        "revfix-7-pinned-decide",
        Some(json!({
            "gateway": {
                "host": "127.0.0.1",
                "port": 29894,
                "admin_token_env": "LOCAILITY_TEST_REVFIX7_UNSET_TOKEN"
            },
            "harness": {"id": "cecli"}
        })),
        None,
    )
    .await;

    let dropins = fx.dir.join("harnesses.d");
    let bin_dir = fx.dir.join("bin");
    fs::create_dir_all(&dropins).unwrap();
    touch_script(&bin_dir.join("mock-open7"), "#!/bin/sh\nexit 0\n");
    touch_script(&bin_dir.join("mock-cecli7"), "#!/bin/sh\nexit 0\n");
    let open_cfg = fx.dir.join("open7.json");
    let cecli_cfg = fx.dir.join("cecli7.yml");
    fs::write(
        dropins.join("h7.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [
                {
                    "id": "opencode",
                    "tier": "recommended",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["mock-open7"],
                    "extra_dirs": [bin_dir.to_str().unwrap()],
                    "config_path": open_cfg.to_str().unwrap(),
                    "wire_strategy": "json_opencode",
                    "run_template": "mock-open7 {model} {prompt}",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": true, "rules": true, "skills": true, "mcp": true, "custom_agents": true, "weak_tool_call_fallback": false}
                },
                {
                    "id": "cecli",
                    "tier": "recommended",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["mock-cecli7"],
                    "extra_dirs": [bin_dir.to_str().unwrap()],
                    "config_path": cecli_cfg.to_str().unwrap(),
                    "wire_strategy": "yaml_aider",
                    "run_template": "mock-cecli7 {model} {prompt}",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": true, "rules": true, "skills": true, "mcp": true, "custom_agents": true, "weak_tool_call_fallback": true}
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let cfg_val = crate::cli_kit::load_config_json(&fx.dir);
    for e in load_harnesses(&fx.dir).unwrap() {
        if matches!(e.id.as_str(), "opencode" | "cecli") {
            wire::sync_harness_config(&e, &cfg_val, false).unwrap();
        }
    }

    let (st, body) = post_json(
        &fx.base_url,
        "/admin/router/decide",
        &json!({"prompt": "implement multi-file feature", "task": "code"}),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(
        body["harness"],
        json!("cecli"),
        "router/decide ignored pinned harness 'cecli': {body}"
    );
    assert_eq!(body["harness_mode"], json!("pinned"));
}

#[test]
fn review_fix_8_custom_dropin_rejects_path_traversal_ids_and_skips_malformed_sibling_files() {
    let dir = std::env::temp_dir().join("locaility-revfix-8-dropins");
    let _ = fs::remove_dir_all(&dir);
    let dropins = dir.join("harnesses.d");
    fs::create_dir_all(&dropins).unwrap();

    fs::write(dropins.join("01-malformed.json"), "{ broken json !!!").unwrap();
    fs::write(
        dropins.join("02-traversal.json"),
        json!({
            "id": "../escape-dir",
            "footprint": "bad",
            "fit": "bad",
            "config_path": "~/.config/bad.env",
            "run_template": "echo {prompt}",
            "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": false, "skills": false, "mcp": false, "custom_agents": false, "weak_tool_call_fallback": true}
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dropins.join("03-valid.json"),
        json!({
            "id": "clean-custom-cli",
            "footprint": "good",
            "fit": "good",
            "config_path": "~/.config/good.env",
            "run_template": "clean-custom-cli {prompt}",
            "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": false, "skills": false, "mcp": false, "custom_agents": false, "weak_tool_call_fallback": true}
        })
        .to_string(),
    )
    .unwrap();

    let loaded = load_harnesses(&dir).expect("malformed sibling drop-in must not break catalog");
    assert!(loaded.iter().any(|h| h.id == "opencode"));
    assert!(loaded.iter().any(|h| h.id == "clean-custom-cli"));
    assert!(
        !loaded.iter().any(|h| h.id.contains("escape-dir")),
        "path-traversal harness id must be rejected"
    );

    let _ = fs::remove_dir_all(&dir);
}
