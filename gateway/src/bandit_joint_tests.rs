// gateway/src/bandit_joint_tests.rs
//! Unit tests for SQLite v4 `harness_scorecards`, auto-harness pool safety,
//! 3-layer decayed external + empirical Thompson Sampling, local/remote LAN
//! pairing, and `PickResult` / `PlanStep` auto-harness enrichment.

use super::*;
use crate::config::{Config, ModelSpec};
use crate::harness::auto_select::{
    enrich_plan_steps, parse_auto_intent, resolve_auto_harness_pool_with_detected,
    AutoHarnessIntent,
};
use crate::harness::intel_sync::{
    write_verified_harness_intel, HarnessIntelBundle, UPSTREAM_HARNESS_ATTR,
};
use crate::harness::{wire, GraveyardEntry};
use crate::profiles::model_intel::{write_verified_model_intel, ModelIntelBundle, ModelIntelEntry};
use crate::schema::{migrate_usage_db, read_db_schema_version, USAGE_DB_SCHEMA_VERSION};
use crate::scorecard::harness_store::{
    get_harness_scorecard, record_harness_outcome, HarnessScorecardKey,
};
use crate::scorecard::store::open_readwrite;
use crate::scorecard::{ModelScorecard, ScorecardKey};
use crate::selector::{SlotSnapshot, Tier};
use crate::strategy::{select_plan, PlanRequest};
use serde_json::json;

#[test]
fn sqlite_v3_migrates_to_v4_adding_harness_scorecards_without_altering_model_scorecards() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE schema_version (version INTEGER NOT NULL);
         INSERT INTO schema_version (version) VALUES (3);",
    )
    .unwrap();
    crate::scorecard::store::migrate(&conn).unwrap();
    conn.execute(
        "INSERT INTO model_scorecards (node_id, hardware_fingerprint, model_id, task_tier, alpha, beta, updated_at)
         VALUES ('local', 'fp1', 'qwen3-coder', 'large', 9.0, 2.0, '2026-12-30T00:00:00Z')",
        [],
    )
    .unwrap();

    let v = migrate_usage_db(&conn).unwrap();
    assert_eq!(v, 4);
    assert_eq!(USAGE_DB_SCHEMA_VERSION, 4);
    assert_eq!(read_db_schema_version(&conn).unwrap(), 4);

    let preserved_alpha: f64 = conn
        .query_row(
            "SELECT alpha FROM model_scorecards WHERE model_id = 'qwen3-coder'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!((preserved_alpha - 9.0).abs() < 1e-6);

    let hkey = HarnessScorecardKey::new("worker-3900x", "fp_w", "qwen3-14b", "cecli", Tier::Medium);
    let updated = record_harness_outcome(
        &conn,
        &hkey,
        true,
        false,
        Some(1200.0),
        Some(65.0),
        Some(0.18),
        0.2,
    )
    .unwrap();
    assert_eq!(updated.total_runs, 1);
    assert!(updated.alpha > updated.beta);

    let fetched = get_harness_scorecard(&conn, &hkey).unwrap().unwrap();
    assert_eq!(fetched.key.node_id, "worker-3900x");
    assert_eq!(fetched.key.harness_id, "cecli");
    assert_eq!(fetched.total_runs, 1);
}

#[test]
fn auto_pool_includes_only_installed_wired_non_excluded_non_graveyard_harnesses() {
    let dir = std::env::temp_dir().join("locaility-auto-pool-safety");
    let _ = std::fs::remove_dir_all(&dir);
    let dropins = dir.join("harnesses.d");
    std::fs::create_dir_all(&dropins).unwrap();

    let opencode_cfg = dir.join("opencode.json");
    let cecli_cfg = dir.join("cecli.yml");
    let aider_cfg = dir.join("aider.yml");
    let claude_env = dir.join("claude-code.env");
    let goose_cfg = dir.join("goose-locaility.json");

    // Override config_path into temp dir so we never touch real ~/.config!
    std::fs::write(
        dropins.join("test-paths.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [
                {
                    "id": "opencode",
                    "tier": "recommended",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["opencode"],
                    "config_path": opencode_cfg.to_str().unwrap(),
                    "wire_strategy": "json_opencode",
                    "run_template": "opencode run --agent build --model locaility/{model} {prompt}",
                    "read_only_template": "opencode run --agent review --model locaility/{model} {prompt}",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": true, "rules": true, "skills": true, "mcp": true, "custom_agents": true, "weak_tool_call_fallback": false}
                },
                {
                    "id": "cecli",
                    "tier": "recommended",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["cecli"],
                    "config_path": cecli_cfg.to_str().unwrap(),
                    "wire_strategy": "yaml_aider",
                    "run_template": "cecli --model openai/{model} --yes --message {prompt}",
                    "read_only_template": "cecli --model openai/{model} --chat-mode ask --yes --message {prompt}",
                    "pairing_hints": {"min_params_b": 4.0, "edit_format": "edit_diff", "min_context_tokens": 16384, "low_ram_friendly": true},
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": true, "rules": true, "skills": true, "mcp": true, "custom_agents": true, "weak_tool_call_fallback": true}
                },
                {
                    "id": "aider",
                    "tier": "verified",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["aider"],
                    "config_path": aider_cfg.to_str().unwrap(),
                    "wire_strategy": "yaml_aider",
                    "run_template": "aider --model openai/{model} --yes --message {prompt}",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": true, "rules": true, "skills": false, "mcp": false, "custom_agents": false, "weak_tool_call_fallback": true}
                },
                {
                    "id": "claude-code",
                    "tier": "verified",
                    "protocol": "anthropic",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["claude"],
                    "config_path": claude_env.to_str().unwrap(),
                    "wire_strategy": "env_profile",
                    "run_template": "claude -p {prompt} --model {model}",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": true, "rules": true, "skills": true, "mcp": true, "custom_agents": true, "weak_tool_call_fallback": false}
                },
                {
                    "id": "goose",
                    "tier": "verified",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["goose"],
                    "config_path": goose_cfg.to_str().unwrap(),
                    "wire_strategy": "json_goose",
                    "run_template": "GOOSE_PROVIDER=locaility GOOSE_MODEL={model} goose run -t {prompt}",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": true, "skills": false, "mcp": true, "custom_agents": false, "weak_tool_call_fallback": false}
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let cfg_json = json!({
        "gateway": {"host": "127.0.0.1", "port": 29876},
        "harness": {"id": "auto", "exclude": ["aider"]},
        "models": {"qwen3-coder": {"context": 32768}}
    });
    std::fs::write(dir.join("config.json"), cfg_json.to_string()).unwrap();

    // Wire opencode, cecli, aider, and goose; leave claude-code UNWIRED on PATH!
    let entries = crate::harness::load_harnesses(&dir).unwrap();
    for id in ["opencode", "cecli", "aider", "goose"] {
        let e = entries.iter().find(|x| x.id == id).unwrap();
        wire::sync_harness_config(e, &cfg_json, false).unwrap();
    }

    // Weekly intel flags goose as archived/flagged dynamically!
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
                reason: "Simulated remote flag test".to_string(),
                replacement_id: Some("opencode".to_string()),
            }],
            ..HarnessIntelBundle::default()
        },
    )
    .unwrap();

    let simulated_installed = vec![
        "opencode".to_string(),
        "cecli".to_string(),
        "aider".to_string(),
        "claude-code".to_string(), // installed on PATH, NOT wired -> must be excluded!
        "goose".to_string(),       // installed & wired, newly graveyard-flagged -> sidelined!
    ];
    let pool = resolve_auto_harness_pool_with_detected(&dir, &cfg_json, Some(&simulated_installed));
    let ids: Vec<&str> = pool.eligible.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, vec!["opencode", "cecli"]);
    assert!(pool.skipped_unwired.contains(&"claude-code".to_string()));
    assert!(pool.excluded_by_user.contains(&"aider".to_string()));
    assert!(pool.sidelined_graveyard.contains(&"goose".to_string()));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn joint_router_fuses_decayed_remote_priors_with_empirical_scorecards_and_enriches_plan() {
    let dir = std::env::temp_dir().join("locaility-joint-router-e2e");
    let _ = std::fs::remove_dir_all(&dir);
    let dropins = dir.join("harnesses.d");
    std::fs::create_dir_all(&dropins).unwrap();

    // 1. Decay check: 0 runs -> 4.0 weight; 15 runs -> < 0.25 weight.
    assert!((decayed_external_weight(0) - 4.0).abs() < 1e-6);
    assert!(decayed_external_weight(15) < 0.25);

    // 2. Remote model_intel prior boosts higher-rated model on cold start, then yields to empirical losses.
    let mut m_bundle = ModelIntelBundle {
        schema_version: 1,
        fetched_at_epoch: 1_700_000_000,
        ..ModelIntelBundle::default()
    };
    m_bundle.models.insert(
        "qwen3-coder-30b-a3b".to_string(),
        ModelIntelEntry {
            canonical_id: "qwen3-coder-30b-a3b".to_string(),
            quality_coding: Some(88.0),
            supported_parameters: vec!["tools".to_string()],
            param_count_b: Some(30.0),
            active_param_b: Some(3.3),
            ..ModelIntelEntry::default()
        },
    );
    m_bundle.models.insert(
        "qwen3-4b".to_string(),
        ModelIntelEntry {
            canonical_id: "qwen3-4b".to_string(),
            quality_coding: Some(54.0),
            param_count_b: Some(4.0),
            ..ModelIntelEntry::default()
        },
    );
    write_verified_model_intel(&dir, &m_bundle).unwrap();

    let neutral = ModelScorecard::ephemeral_neutral_prior(
        ScorecardKey::new("local", "fp1", "qwen3-coder", Tier::Large),
        5.0,
        "2026-12-31T00:00:00Z",
    );
    let spec_30b = ModelSpec {
        source: Some("unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF".to_string()),
        params_b: Some(30.0),
        memory_gib: 18.0,
        ..ModelSpec::default()
    };
    let fused_cold = fuse_model_external_prior(
        &neutral,
        "qwen3-coder",
        Some(&spec_30b),
        Some("code"),
        Some(&m_bundle),
    );
    assert!(
        fused_cold.posterior_mean() > 0.65,
        "cold-start posterior should incorporate remote 88.0 coding rating"
    );

    // After 20 empirical failures, empirical data dominates remote rating!
    let mut empirical_bad = neutral.clone();
    empirical_bad.alpha = 3.0;
    empirical_bad.beta = 22.0;
    empirical_bad.total_runs = 20;
    let fused_hot = fuse_model_external_prior(
        &empirical_bad,
        "qwen3-coder",
        Some(&spec_30b),
        Some("code"),
        Some(&m_bundle),
    );
    assert!(fused_hot.posterior_mean() < 0.20);

    // 3. Set up two wired harnesses (`opencode` tool-loop + `cecli` edit-diff) and local GPU + remote worker CPU slots.
    let bin_dir = dir.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::write(bin_dir.join("mock-open-joint"), b"#!/bin/sh\nexit 0\n").unwrap();
    std::fs::write(bin_dir.join("mock-cecli-joint"), b"#!/bin/sh\nexit 0\n").unwrap();
    let opencode_cfg = dir.join("opencode.json");
    let cecli_cfg = dir.join("cecli.yml");
    std::fs::write(
        dropins.join("pair.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [
                {
                    "id": "opencode",
                    "tier": "recommended",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["mock-open-joint"],
                    "extra_dirs": [bin_dir.to_str().unwrap()],
                    "config_path": opencode_cfg.to_str().unwrap(),
                    "wire_strategy": "json_opencode",
                    "run_template": "opencode run --agent build --model locaility/{model} {prompt}",
                    "read_only_template": "opencode run --agent review --model locaility/{model} {prompt}",
                    "pairing_hints": {"min_params_b": 14.0, "edit_format": "tool_call", "min_context_tokens": 32768, "low_ram_friendly": true},
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": true, "rules": true, "skills": true, "mcp": true, "custom_agents": true, "weak_tool_call_fallback": false}
                },
                {
                    "id": "cecli",
                    "tier": "recommended",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["mock-cecli-joint"],
                    "extra_dirs": [bin_dir.to_str().unwrap()],
                    "config_path": cecli_cfg.to_str().unwrap(),
                    "wire_strategy": "yaml_aider",
                    "run_template": "cecli --model openai/{model} --yes --message {prompt}",
                    "read_only_template": "cecli --model openai/{model} --chat-mode ask --yes --message {prompt}",
                    "pairing_hints": {"min_params_b": 4.0, "edit_format": "edit_diff", "min_context_tokens": 16384, "low_ram_friendly": true},
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": true, "rules": true, "skills": true, "mcp": true, "custom_agents": true, "weak_tool_call_fallback": true}
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let cfg_val = json!({
        "runtime": "static",
        "gateway": {"host": "127.0.0.1", "port": 29876},
        "harness": {"id": "auto"},
        "models": {
            "qwen3-coder": {
                "source": "unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF",
                "params_b": 30.0,
                "memory_gib": 18.0,
                "context": 65536,
                "roles": ["code", "reasoning"]
            },
            "qwen3-4b": {
                "source": "bartowski/Qwen3-4B-GGUF",
                "params_b": 4.0,
                "memory_gib": 3.5,
                "context": 32768,
                "roles": ["triage", "writing", "code"]
            }
        }
    });
    std::fs::write(dir.join("config.json"), cfg_val.to_string()).unwrap();
    let mut cfg = Config::from_value(&cfg_val).unwrap();
    cfg.source_path = Some(dir.join("config.json"));

    let entries = crate::harness::load_harnesses(&dir).unwrap();
    for id in ["opencode", "cecli"] {
        let e = entries.iter().find(|x| x.id == id).unwrap();
        wire::sync_harness_config(e, &cfg_val, false).unwrap();
    }
    let pool = resolve_auto_harness_pool_with_detected(
        &dir,
        &cfg_val,
        Some(&["opencode".to_string(), "cecli".to_string()]),
    );

    let slots = vec![
        SlotSnapshot {
            name: "slot1".into(),
            node: "local".into(),
            device: "gpu".into(),
            memory_gib: 20.4,
            model: Some("qwen3-coder".into()),
            ready: true,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "worker-cpu".into(),
            node: "worker-3900x".into(),
            device: "cpu".into(),
            memory_gib: 24.0,
            model: Some("qwen3-4b".into()),
            ready: true,
            ..SlotSnapshot::default()
        },
    ];

    // Ensure SQLite DB exists.
    let _conn = open_readwrite(&dir).unwrap();

    // Build intent on warm GPU 30B tool model -> picks (qwen3-coder, opencode).
    let build_ranked = rank_joint_arms(
        &cfg,
        &slots,
        &pool.eligible,
        &dir,
        AutoHarnessIntent::Build,
        Tier::Large,
        Some("code"),
        false,
        Some(42),
    );
    assert!(!build_ranked.is_empty());
    assert_eq!(build_ranked[0].model, "qwen3-coder");
    assert_eq!(build_ranked[0].harness, "opencode");

    // Single-small-model CPU host on Edit intent -> picks (qwen3-4b, cecli) on worker-3900x!
    let mut small_only_cfg = cfg.clone();
    small_only_cfg.models.remove("qwen3-coder");
    let cpu_only_slots = vec![slots[1].clone()];
    let edit_ranked = rank_joint_arms(
        &small_only_cfg,
        &cpu_only_slots,
        &pool.eligible,
        &dir,
        AutoHarnessIntent::Edit,
        Tier::Small,
        Some("edit"),
        false,
        Some(42),
    );
    assert_eq!(edit_ranked[0].model, "qwen3-4b");
    assert_eq!(edit_ranked[0].harness, "cecli");
    assert_eq!(edit_ranked[0].node, "worker-3900x");

    // Review intent (`auto:review`) selects read-only command template (`--agent review` or `--chat-mode ask`).
    assert_eq!(
        parse_auto_intent(Some("auto:review"), None, None, false),
        Some(AutoHarnessIntent::Review)
    );
    let rev_ranked = rank_joint_arms(
        &cfg,
        &slots,
        &pool.eligible,
        &dir,
        AutoHarnessIntent::Review,
        Tier::Large,
        Some("review"),
        true,
        Some(42),
    );
    assert!(
        rev_ranked[0].cmd_hint.contains("review") || rev_ranked[0].cmd_hint.contains("ask"),
        "expected read-only review template in cmd_hint, got: {}",
        rev_ranked[0].cmd_hint
    );

    // Parallel PlanStep enrichment assigns per-step harness + harness_cmd_hint!
    let mut plan = select_plan(
        &cfg,
        &slots,
        &|_| true,
        &PlanRequest {
            subtasks: vec![
                "implement multi-file OAuth middleware".to_string(),
                "fix typo in README".to_string(),
            ],
            ..PlanRequest::default()
        },
    )
    .unwrap();
    enrich_plan_steps(&mut plan, &cfg, &slots, &dir, Some("auto"));
    assert_eq!(plan.steps.len(), 2);
    assert!(plan.steps.iter().all(|s| s.harness.is_some()));
    assert!(plan.steps.iter().all(|s| s.harness_cmd_hint.is_some()));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn facet_and_bridge_aware_joint_router_handles_wired_mcp_offline_dcc_and_bridge_prompts() {
    use crate::facets::extract_prompt_facets;
    use crate::harness::bridge_advisor::evaluate_bridge_upgrade_with_probes;
    use crate::harness::bridges::{load_bridges, wire_bridge_into_harness, BridgeExecutionMode};
    use crate::scorecard::facet_store::record_facet_lineage_outcome;

    let dir = crate::kit::test_env::unique_temp_dir("locaility-joint-dcc-bridge");
    let dropins = dir.join("harnesses.d");
    std::fs::create_dir_all(&dropins).unwrap();
    let oc_cfg = dir.join("opencode.json");
    let pipe_cfg = dir.join("aichat.yaml");

    std::fs::write(
        dropins.join("dcc.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [
                {
                    "id": "opencode",
                    "tier": "recommended",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["opencode"],
                    "config_path": oc_cfg.to_str().unwrap(),
                    "mcp_config_path": oc_cfg.to_str().unwrap(),
                    "mcp_format": "json_opencode",
                    "wire_strategy": "json_opencode",
                    "run_template": "opencode run --model locaility/{model} {prompt}",
                    "pairing_hints": {"min_params_b": 14.0, "edit_format": "tool_call", "min_context_tokens": 32768, "low_ram_friendly": true},
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": true, "rules": true, "skills": true, "mcp": true, "custom_agents": true, "weak_tool_call_fallback": false}
                },
                {
                    "id": "aichat",
                    "tier": "utility",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["aichat"],
                    "config_path": pipe_cfg.to_str().unwrap(),
                    "wire_strategy": "yaml_aichat",
                    "run_template": "aichat -m locaility:{model} {prompt}",
                    "pairing_hints": {"min_params_b": 4.0, "edit_format": "chat_pipe", "min_context_tokens": 8192, "low_ram_friendly": true},
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": true, "rules": false, "skills": false, "mcp": false, "custom_agents": false, "weak_tool_call_fallback": true}
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let cfg_val = json!({
        "runtime": "static",
        "gateway": {"host": "127.0.0.1", "port": 29876},
        "harness": {"id": "auto"},
        "models": {
            "qwen3-general-32b": {
                "params_b": 32.0,
                "memory_gib": 18.0,
                "context": 65536,
                "roles": ["code"]
            },
            "maya-rig-specialist-14b": {
                "params_b": 14.0,
                "memory_gib": 9.5,
                "context": 32768,
                "roles": ["code"],
                "facets": ["spatial-3d/dcc/maya"]
            }
        }
    });
    std::fs::write(dir.join("config.json"), cfg_val.to_string()).unwrap();
    let mut cfg = Config::from_value(&cfg_val).unwrap();
    cfg.source_path = Some(dir.join("config.json"));

    let all_entries = crate::harness::load_harnesses(&dir).unwrap();
    let entries: Vec<_> = all_entries
        .into_iter()
        .filter(|e| matches!(e.id.as_str(), "opencode" | "aichat"))
        .collect();
    for e in &entries {
        wire::sync_harness_config(e, &cfg_val, false).unwrap();
    }

    let slots = vec![
        SlotSnapshot {
            name: "gpu0".into(),
            node: "local".into(),
            device: "gpu".into(),
            memory_gib: 24.0,
            model: Some("qwen3-general-32b".into()),
            ready: true,
            node_healthy: true,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "gpu1".into(),
            node: "local".into(),
            device: "gpu".into(),
            memory_gib: 16.0,
            model: Some("maya-rig-specialist-14b".into()),
            ready: true,
            node_healthy: true,
            ..SlotSnapshot::default()
        },
    ];

    // Record empirical `facet_scorecards` passes on `spatial-3d/dcc/maya` for `maya-rig-specialist-14b`.
    let local_fp = crate::scorecard::fingerprint::local_hardware_fingerprint(&cfg, &slots);
    let conn = open_readwrite(&dir).unwrap();
    for _ in 0..8 {
        record_facet_lineage_outcome(
            &conn,
            "local",
            &local_fp,
            "maya-rig-specialist-14b",
            Some("spatial-3d/dcc/maya"),
            Tier::Large,
            true,
            false,
            Some(500.0),
            Some(62.0),
            Some(0.05),
            &cfg.router,
        )
        .unwrap();
    }
    drop(conn);

    // 1. Offline Maya authoring (Maya binary NOT installed, maya-mcp NOT wired):
    // Both harnesses remain valid in `OfflineAuthoring` mode and specialist model wins!
    let maya_fa = extract_prompt_facets(
        "Write a Maya Python IK/FK limb rig using maya.cmds for hero_rig.ma",
        None,
        None,
    );
    let offline_ranked = rank_joint_arms_for_facet(
        &cfg,
        &slots,
        &entries,
        &dir,
        AutoHarnessIntent::Build,
        Tier::Large,
        Some("spatial-3d/dcc/maya"),
        Some(&maya_fa),
        false,
        Some(77),
    );
    assert!(!offline_ranked.is_empty());
    assert_eq!(offline_ranked[0].model, "maya-rig-specialist-14b");
    assert_eq!(
        offline_ranked[0].bridge_mode,
        Some(BridgeExecutionMode::OfflineAuthoring)
    );
    assert!(
        offline_ranked.iter().any(|r| r.harness == "aichat"),
        "offline script authoring must not disqualify non-MCP harnesses when Maya is absent"
    );

    // 2. Wire `maya-mcp` into `opencode`: `(maya-rig-specialist-14b, opencode)` jumps to `WiredMcp` #1!
    let bridges = load_bridges(&dir).unwrap();
    let maya_bridge = bridges.iter().find(|b| b.id == "maya-mcp").unwrap();
    let h_opencode = entries.iter().find(|h| h.id == "opencode").unwrap();
    wire_bridge_into_harness(maya_bridge, h_opencode, true, false).unwrap();

    let wired_ranked = rank_joint_arms_for_facet(
        &cfg,
        &slots,
        &entries,
        &dir,
        AutoHarnessIntent::Build,
        Tier::Large,
        Some("spatial-3d/dcc/maya"),
        Some(&maya_fa),
        false,
        Some(77),
    );
    assert_eq!(wired_ranked[0].model, "maya-rig-specialist-14b");
    assert_eq!(wired_ranked[0].harness, "opencode");
    assert_eq!(
        wired_ranked[0].bridge_mode,
        Some(BridgeExecutionMode::WiredMcp)
    );

    // 3. Blender detected locally in HeadlessBatchCli mode without `blender-mcp` wired ->
    // emits dismissible `BridgeInstallPrompt`!
    let blender_fa = extract_prompt_facets(
        "Build a procedural Geometry Nodes vine generator in Blender bpy",
        None,
        None,
    );
    let fake_blender = dir.join("blender");
    std::fs::write(&fake_blender, b"#!/bin/sh\nexit 0\n").unwrap();
    let prompt = evaluate_bridge_upgrade_with_probes(
        &dir,
        &entries,
        &blender_fa,
        Some(&[("blender-mcp", fake_blender)]),
    )
    .expect("detected unwired Blender host must emit BridgeInstallPrompt");
    assert_eq!(prompt.bridge_id, "blender-mcp");
    assert_eq!(prompt.current_mode, BridgeExecutionMode::HeadlessBatchCli);
    assert!(prompt.target_harnesses.contains(&"opencode".to_string()));

    // 4. Review fix #8: Creative multi-role chain enforces slot memory/pin fit (rejecting a 48 GiB VLM
    // on a 24 GiB slot) and never double-books a single empty slot across asset_gen + render_critic!
    let mut chain_cfg = cfg.clone();
    chain_cfg.models.insert(
        "huge-vlm-72b".to_string(),
        ModelSpec {
            tier: Some("large".into()),
            memory_gib: 48.0,
            roles: vec!["vision".into()],
            modalities: vec!["text".into(), "image_in".into()],
            ..ModelSpec::default()
        },
    );
    let plan_oversized = crate::strategy::select_plan(
        &chain_cfg,
        &slots,
        &|_| true,
        &crate::strategy::PlanRequest {
            prompt: "Build a Blender bpy scene and render a Cycles preview".into(),
            allow_chain: true,
            allow_swap: true,
            ..crate::strategy::PlanRequest::default()
        },
    )
    .unwrap();
    assert!(
        !plan_oversized
            .steps
            .iter()
            .any(|s| s.model == "huge-vlm-72b"),
        "48 GiB VLM must not be scheduled onto a 24 GiB slot in creative chain"
    );
    let mut ro_entry = entries[0].clone();
    ro_entry.read_only_template = Some("opencode run --read-only -m {model} {prompt}".into());
    std::fs::write(
        dropins.join("ro.json"),
        json!({"harnesses": [ro_entry]}).to_string(),
    )
    .unwrap();
    let mut pinned_plan = plan_oversized.clone();
    pinned_plan.steps[0].role = "render_critic".into();
    crate::harness::auto_select::enrich_plan_steps(
        &mut pinned_plan,
        &chain_cfg,
        &slots,
        &dir,
        Some("opencode"),
    );
    assert!(pinned_plan.steps[0]
        .harness_cmd_hint
        .as_deref()
        .is_some_and(|h| h.contains("--read-only")));

    let _ = std::fs::remove_dir_all(&dir);
}
