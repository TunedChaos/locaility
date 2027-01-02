// crates/locaility-domain/src/bandit/bandit_joint_dcc_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Facet- and bridge-aware joint router tests covering wired MCP, offline DCC,
//! and creative multi-role chains.

use super::*;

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

    // 1. Offline Maya authoring (Maya binary NOT installed, maya-mcp NOT wired).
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

    // 4. Creative multi-role chain enforces slot memory/pin fit (rejecting a 48 GiB VLM on a 24 GiB slot).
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
