// crates/locaility-domain/src/harness/bridges_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for the Companion MCP & CLI Tool-Bridge catalog, 4-mode execution
//! ladder, backup-first JSON/TOML/YAML MCP wiring, and commercial DCC safety guard.

use std::fs;

use serde_json::{json, Value};

use super::bridges::*;
use super::bridges_detect::*;
use super::HarnessEntry;

fn mock_harness(id: &str, mcp_format: &str, mcp_path: &std::path::Path) -> HarnessEntry {
    serde_json::from_value(json!({
        "id": id,
        "footprint": "test",
        "fit": "test",
        "config_path": mcp_path.to_str().unwrap(),
        "mcp_config_path": mcp_path.to_str().unwrap(),
        "mcp_format": mcp_format,
        "run_template": format!("{id} {{model}} {{prompt}}"),
        "capabilities": {
            "multi_model": true,
            "non_interactive": true,
            "read_only_agent": true,
            "rules": true,
            "skills": true,
            "mcp": true,
            "custom_agents": true,
            "weak_tool_call_fallback": false
        }
    }))
    .unwrap()
}

#[test]
fn embedded_bridge_catalog_covers_3d_dccs_cad_eda_games_science_re_and_4_mode_ladder() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-bridges-cat");
    let bridges = load_bridges(&dir).expect("embedded mcp_bridges.json must parse");
    for expected in [
        "blender-mcp",
        "maya-mcp",
        "3dsmax-bridge",
        "houdini-mcp",
        "freecad-mcp",
        "openscad-cli",
        "kicad-mcp",
        "godot-mcp",
        "unity-mcp",
        "unreal-mcp",
        "ghidra-mcp",
        "qgis-mcp",
        "kwin-mcp",
        "playwright-mcp",
    ] {
        assert!(
            bridges.iter().any(|b| b.id == expected),
            "missing vetted companion bridge '{expected}'"
        );
    }

    // Verify 4-mode execution ladder precedence:
    // 1. WiredMcp beats everything when MCP is wired into an active harness.
    assert_eq!(
        resolve_bridge_mode(true, true, true, true),
        BridgeExecutionMode::WiredMcp
    );
    assert_eq!(
        resolve_bridge_mode(true, false, false, false),
        BridgeExecutionMode::WiredMcp
    );
    // 2. HeadlessBatchCli wins when host binary + batch CLI exist without wired MCP.
    assert_eq!(
        resolve_bridge_mode(false, true, true, true),
        BridgeExecutionMode::HeadlessBatchCli
    );
    // 3. GuiComputerUse wins when host app exists without batch CLI, if GUI control is available.
    assert_eq!(
        resolve_bridge_mode(false, true, false, true),
        BridgeExecutionMode::GuiComputerUse
    );
    // 4. OfflineAuthoring when host DCC app is not installed (or GUI unavailable without batch CLI).
    assert_eq!(
        resolve_bridge_mode(false, false, true, true),
        BridgeExecutionMode::OfflineAuthoring
    );
    assert_eq!(
        resolve_bridge_mode(false, true, false, false),
        BridgeExecutionMode::OfflineAuthoring
    );

    // Non-destructive directory probe finds mock `mayapy` without executing it.
    let fake_autodesk = dir.join("Autodesk/maya2026/bin");
    fs::create_dir_all(&fake_autodesk).unwrap();
    let fake_bin = if cfg!(windows) {
        fake_autodesk.join("mayapy.exe")
    } else {
        fake_autodesk.join("mayapy")
    };
    fs::write(&fake_bin, b"#!/bin/sh\nexit 0\n").unwrap();
    let found = detect_host_binary_in_dirs(
        &["mayapy".to_string()],
        std::slice::from_ref(&fake_autodesk),
        false,
    );
    assert_eq!(found.as_deref(), Some(fake_bin.as_path()));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn wiring_and_removing_bridge_preserves_existing_mcp_servers_creates_backups_and_honors_dry_run() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-bridges-wire");
    let bridges = load_bridges(&dir).unwrap();
    let blender = bridges.iter().find(|b| b.id == "blender-mcp").unwrap();
    let godot = bridges.iter().find(|b| b.id == "godot-mcp").unwrap();

    // 1. JsonOpencode (`mcp` object) with pre-existing user server + unrelated settings.
    let opencode_path = dir.join("opencode.json");
    fs::write(
        &opencode_path,
        serde_json::to_string_pretty(&json!({
            "theme": "gruvbox",
            "mcp": {
                "user-github": {"type": "local", "command": ["npx", "gh-mcp"]}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let h_opencode = mock_harness("opencode", "json_opencode", &opencode_path);

    // Dry-run touches nothing and creates no backup.
    let dry = wire_bridge_into_harness(blender, &h_opencode, false, true).unwrap();
    assert!(dry.action.contains("would"));
    assert!(!is_bridge_wired_in_harness(blender, &h_opencode));

    // Real wire creates `.locaility-bak-*` backup and merges `blender` alongside `user-github`.
    let wired = wire_bridge_into_harness(blender, &h_opencode, false, false).unwrap();
    assert!(wired.backup.as_ref().is_some_and(|b| b.is_file()));
    assert!(is_bridge_wired_in_harness(blender, &h_opencode));
    let parsed_oc: Value =
        serde_json::from_str(&fs::read_to_string(&opencode_path).unwrap()).unwrap();
    assert_eq!(parsed_oc["theme"], "gruvbox");
    assert_eq!(parsed_oc["mcp"]["user-github"]["type"], "local");

    // Remove cleans up only `blender-mcp` while preserving `user-github` and `theme`.
    let removed = remove_bridge_from_harness(blender, &h_opencode, false).unwrap();
    assert!(removed.action.contains("removed"));
    assert!(!is_bridge_wired_in_harness(blender, &h_opencode));
    let after_oc: Value =
        serde_json::from_str(&fs::read_to_string(&opencode_path).unwrap()).unwrap();
    assert_eq!(after_oc["theme"], "gruvbox");
    assert_eq!(after_oc["mcp"]["user-github"]["type"], "local");

    // 2. JsonMcpServers (`mcpServers` in cecli/crush) + TomlMcpServers (`mcp_servers` in codex).
    let cecli_path = dir.join("cecli-mcp.json");
    let h_cecli = mock_harness("cecli", "json_mcp_servers", &cecli_path);
    wire_bridge_into_harness(godot, &h_cecli, false, false).unwrap();
    assert!(is_bridge_wired_in_harness(godot, &h_cecli));

    let codex_path = dir.join("codex.toml");
    fs::write(
        &codex_path,
        "model = \"qwen3-coder\"\n\n[mcp_servers.existing]\ncommand = \"uvx\"\nargs = [\"existing-mcp\"]\n",
    )
    .unwrap();
    let h_codex = mock_harness("codex", "toml_mcp_servers", &codex_path);
    wire_bridge_into_harness(blender, &h_codex, false, false).unwrap();
    assert!(is_bridge_wired_in_harness(blender, &h_codex));
    let codex_raw = fs::read_to_string(&codex_path).unwrap();
    assert!(codex_raw.contains("existing-mcp"));
    remove_bridge_from_harness(blender, &h_codex, false).unwrap();
    assert!(!is_bridge_wired_in_harness(blender, &h_codex));
    assert!(fs::read_to_string(&codex_path)
        .unwrap()
        .contains("existing-mcp"));

    // Review fixes #2 & #6:
    // (a) Goose YAML merges into an existing top-level `extensions:` sequence without duplicate
    // top-level `extensions:` keys and removes cleanly across multiple bridges!
    let goose_path = dir.join("goose-config.yaml");
    fs::write(
        &goose_path,
        "GOOSE_MODEL: qwen3-coder\nextensions:\n  developer:\n    enabled: true\n    type: builtin\n",
    )
    .unwrap();
    let h_goose = mock_harness("goose", "yaml_goose", &goose_path);
    wire_bridge_into_harness(blender, &h_goose, false, false).unwrap();
    wire_bridge_into_harness(godot, &h_goose, false, false).unwrap();
    assert!(is_bridge_wired_in_harness(blender, &h_goose));
    assert!(is_bridge_wired_in_harness(godot, &h_goose));
    let goose_wired = fs::read_to_string(&goose_path).unwrap();
    let ext_headers = goose_wired
        .lines()
        .filter(|l| l.trim() == "extensions:")
        .count();
    assert_eq!(
        ext_headers, 1,
        "Goose YAML must contain exactly one top-level extensions: mapping, got:\n{goose_wired}"
    );
    assert!(goose_wired.contains("developer:"));
    remove_bridge_from_harness(blender, &h_goose, false).unwrap();
    assert!(!is_bridge_wired_in_harness(blender, &h_goose));
    assert!(is_bridge_wired_in_harness(godot, &h_goose));
    let goose_after_rm = fs::read_to_string(&goose_path).unwrap();
    assert!(!goose_after_rm.contains("blender-mcp"));
    assert!(goose_after_rm.contains("developer:"));

    // (b) Re-wiring preserves user-customized `env`/`environment` keys, and idempotent TOML re-wire returns `unchanged` without creating extra backups!
    fs::write(
        &opencode_path,
        serde_json::to_string_pretty(&json!({
            "mcp": {
                "blender": {
                    "type": "local",
                    "command": ["uvx", "blender-mcp"],
                    "environment": {"BLENDER_PORT": "9877"}
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    wire_bridge_into_harness(blender, &h_opencode, false, false).unwrap();
    let oc_re: Value = serde_json::from_str(&fs::read_to_string(&opencode_path).unwrap()).unwrap();
    assert_eq!(
        oc_re["mcp"]["blender"]["environment"]["BLENDER_PORT"],
        json!("9877")
    );

    wire_bridge_into_harness(blender, &h_codex, false, false).unwrap();
    let idem = wire_bridge_into_harness(blender, &h_codex, false, false).unwrap();
    assert_eq!(idem.action, "unchanged");
    assert!(idem.backup.is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn commercial_dcc_bridges_enforce_explicit_consent_and_dismissal_memory_persists() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-bridges-commercial");
    let bridges = load_bridges(&dir).unwrap();
    let maya = bridges.iter().find(|b| b.id == "maya-mcp").unwrap();
    assert!(maya.commercial_addon_notice);

    let oc_path = dir.join("opencode.json");
    let h_opencode = mock_harness("opencode", "json_opencode", &oc_path);

    // Without explicit commercial add-in acknowledgment, wiring refuses cleanly without writing disk.
    let err = wire_bridge_into_harness(maya, &h_opencode, false, false)
        .expect_err("commercial bridge must require explicit allow_commercial_addon consent");
    assert!(err.contains("commercial") || err.contains("consent"));
    assert!(!oc_path.exists());

    // With explicit acknowledgment, client-side MCP config wires cleanly (still touching zero Maya host files).
    wire_bridge_into_harness(maya, &h_opencode, true, false).unwrap();
    assert!(is_bridge_wired_in_harness(maya, &h_opencode));

    // Dismissal persistence + reset.
    assert!(load_dismissed_bridges(&dir).is_empty());
    let list = dismiss_bridge_recommendation(&dir, Some("blender-mcp"), false).unwrap();
    assert_eq!(list, vec!["blender-mcp".to_string()]);
    assert_eq!(
        load_dismissed_bridges(&dir),
        vec!["blender-mcp".to_string()]
    );
    let cleared = dismiss_bridge_recommendation(&dir, None, true).unwrap();
    assert!(cleared.is_empty());

    let _ = fs::remove_dir_all(&dir);
}
