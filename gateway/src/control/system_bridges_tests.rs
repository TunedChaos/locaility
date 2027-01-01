// gateway/src/control/system_bridges_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and integration tests for Task 6 Companion Tool-Bridges across
//! `/admin/control/system`, `locaility harness bridge` CLI, `locaility_harness`
//! MCP actions, shell completions, and TUI macro-domain classification.

use std::fs;

use serde_json::{json, Value};

use super::api_tests::{get_json, post_json, start_fixture};
use crate::cli_completions::render_completions;
use crate::harness::cmd_harness;
use crate::mcp::tools_harness;
use crate::tui::facets_tui;

#[tokio::test]
async fn system_api_and_mcp_expose_companion_bridges_and_enforce_commercial_consent_and_backups() {
    let fx = start_fixture(
        "bridges-system-api",
        Some(json!({
            "gateway": {
                "host": "127.0.0.1",
                "port": 29891,
                "admin_token_env": "LOCAILITY_TEST_SYS_BRIDGES_UNSET_TOKEN"
            },
            "harness": {"id": "auto", "exclude": []}
        })),
        None,
    )
    .await;
    let dropins = fx.dir.join("harnesses.d");
    fs::create_dir_all(&dropins).unwrap();
    let mock_mcp_cfg = fx.dir.join("mock-opencode.json");
    fs::write(
        &mock_mcp_cfg,
        serde_json::to_string_pretty(&json!({
            "mcp": {
                "user-existing": {
                    "type": "local",
                    "command": ["npx", "existing-mcp"]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        dropins.join("mock-opencode.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [{
                "id": "mock-opencode",
                "name": "Mock OpenCode",
                "footprint": "test",
                "fit": "test",
                "binaries": ["sh"],
                "config_path": fx.dir.join("mock-oc-cfg.json").to_str().unwrap(),
                "mcp_config_path": mock_mcp_cfg.to_str().unwrap(),
                "wire_strategy": "json_opencode",
                "mcp_format": "json_opencode",
                "run_template": "sh {model} {prompt}",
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
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    // 1. GET /admin/control/system includes `companion_bridges` with all 14 vetted bridges.
    let (st, snap) = get_json(&fx.base_url, "/admin/control/system").await;
    assert_eq!(st, 200);
    let bridges = snap["companion_bridges"]
        .as_array()
        .expect("companion_bridges array in GET /admin/control/system");
    assert!(
        bridges.len() >= 14,
        "expected >= 14 bridges, got {}",
        bridges.len()
    );
    for expected in [
        "blender-mcp",
        "maya-mcp",
        "3dsmax-bridge",
        "houdini-mcp",
        "freecad-mcp",
        "godot-mcp",
        "ghidra-mcp",
        "qgis-mcp",
    ] {
        assert!(
            bridges.iter().any(|b| b["id"] == expected),
            "missing bridge {expected}"
        );
    }

    // 2. Commercial DCC bridge (`maya-mcp`) refuses wiring without `allow_commercial_addon: true`.
    let (st_deny, deny_body) = post_json(
        &fx.base_url,
        "/admin/control/system",
        &json!({
            "action": "bridge_wire",
            "bridge": "maya-mcp",
            "harness": "mock-opencode",
            "dry_run": false
        }),
    )
    .await;
    assert_eq!(
        st_deny, 400,
        "commercial bridge must require consent: {deny_body}"
    );

    // With explicit `allow_commercial_addon: true`, dry_run previews and apply wires + backs up.
    let (st_preview, preview_body) = post_json(
        &fx.base_url,
        "/admin/control/system",
        &json!({
            "action": "bridge_wire",
            "bridge": "maya-mcp",
            "harness": "mock-opencode",
            "allow_commercial_addon": true,
            "dry_run": true
        }),
    )
    .await;
    assert_eq!(
        st_preview, 200,
        "dry_run bridge_wire failed: {preview_body}"
    );
    assert_eq!(preview_body["dry_run"], json!(true));

    let (st_wire, wire_body) = post_json(
        &fx.base_url,
        "/admin/control/system",
        &json!({
            "action": "bridge_wire",
            "bridge": "blender-mcp",
            "harness": "mock-opencode",
            "dry_run": false
        }),
    )
    .await;
    assert_eq!(st_wire, 200, "bridge_wire failed: {wire_body}");
    let after_wire: Value =
        serde_json::from_str(&fs::read_to_string(&mock_mcp_cfg).unwrap()).unwrap();
    assert!(
        after_wire["mcp"]["user-existing"].is_object(),
        "must preserve existing user MCP server"
    );
    assert!(
        after_wire["mcp"]["blender"].is_object(),
        "must wire blender MCP server: {after_wire}"
    );
    let has_bak = fs::read_dir(&fx.dir)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains(".locaility-bak-"));
    assert!(has_bak, "expected timestamped .locaility-bak-* backup file");

    // 3. bridge_dismiss and bridge_remove work via Admin API and MCP tool.
    assert!(!tools_harness::is_mutating_call(
        &json!({"action": "bridge_list"})
    ));
    assert!(!tools_harness::is_mutating_call(
        &json!({"action": "bridge_detect"})
    ));
    assert!(tools_harness::is_mutating_call(
        &json!({"action": "bridge_wire"})
    ));
    assert!(tools_harness::is_mutating_call(
        &json!({"action": "bridge_remove"})
    ));
    assert!(tools_harness::is_mutating_call(
        &json!({"action": "bridge_dismiss"})
    ));

    let mcp_det = tools_harness::call(
        "locaility_harness",
        &json!({"action": "bridge_detect"}),
        &fx.dir,
    )
    .await
    .expect("locaility_harness bridge_detect response");
    assert_ne!(
        mcp_det["isError"],
        json!(true),
        "MCP bridge_detect failed: {mcp_det}"
    );

    let (st_dis, dis_body) = post_json(
        &fx.base_url,
        "/admin/control/system",
        &json!({
            "action": "bridge_dismiss",
            "bridge": "houdini-mcp",
            "dry_run": false
        }),
    )
    .await;
    assert_eq!(st_dis, 200, "bridge_dismiss failed: {dis_body}");
    assert!(dis_body["dismissed_bridges"]
        .as_array()
        .unwrap()
        .contains(&json!("houdini-mcp")));

    let (st_rm, rm_body) = post_json(
        &fx.base_url,
        "/admin/control/system",
        &json!({
            "action": "bridge_remove",
            "bridge": "blender-mcp",
            "harness": "mock-opencode",
            "dry_run": false
        }),
    )
    .await;
    assert_eq!(st_rm, 200, "bridge_remove failed: {rm_body}");
    let after_rm: Value =
        serde_json::from_str(&fs::read_to_string(&mock_mcp_cfg).unwrap()).unwrap();
    assert!(after_rm["mcp"].get("blender").is_none());
    assert!(after_rm["mcp"]["user-existing"].is_object());
}

#[test]
fn cli_harness_bridge_completions_and_tui_macro_domains_work_cleanly() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-cli-bridge-test");
    let dropins = dir.join("harnesses.d");
    fs::create_dir_all(&dropins).unwrap();
    let mock_cfg = dir.join("mock-cecli-mcp.json");
    fs::write(
        dropins.join("mock-cecli.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [{
                "id": "mock-cecli",
                "footprint": "test",
                "fit": "test",
                "binaries": ["sh"],
                "config_path": dir.join("cecli.yml").to_str().unwrap(),
                "mcp_config_path": mock_cfg.to_str().unwrap(),
                "wire_strategy": "yaml_aider",
                "mcp_format": "json_mcp_servers",
                "run_template": "sh {model} {prompt}",
                "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": true, "skills": false, "mcp": true, "custom_agents": false, "weak_tool_call_fallback": true}
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    assert_eq!(
        cmd_harness(&["bridge".into(), "list".into(), "--json".into()], &dir),
        0
    );
    assert_eq!(
        cmd_harness(&["bridge".into(), "detect".into(), "--json".into()], &dir),
        0
    );
    // Commercial bridge without --allow-commercial-addon exits 2.
    assert_eq!(
        cmd_harness(
            &[
                "bridge".into(),
                "wire".into(),
                "maya-mcp".into(),
                "--harness".into(),
                "mock-cecli".into()
            ],
            &dir
        ),
        2
    );
    // Commercial bridge WITH --allow-commercial-addon succeeds and writes mcpServers.maya.
    assert_eq!(
        cmd_harness(
            &[
                "bridge".into(),
                "wire".into(),
                "maya-mcp".into(),
                "--harness".into(),
                "mock-cecli".into(),
                "--allow-commercial-addon".into()
            ],
            &dir
        ),
        0
    );
    let parsed: Value = serde_json::from_str(&fs::read_to_string(&mock_cfg).unwrap()).unwrap();
    assert!(parsed["mcpServers"]["maya"].is_object());

    assert_eq!(
        cmd_harness(
            &[
                "bridge".into(),
                "remove".into(),
                "maya-mcp".into(),
                "--harness".into(),
                "mock-cecli".into()
            ],
            &dir
        ),
        0
    );
    assert_eq!(
        cmd_harness(
            &["bridge".into(), "dismiss".into(), "blender-mcp".into()],
            &dir
        ),
        0
    );

    for shell in ["bash", "zsh", "fish", "powershell"] {
        let script = render_completions(shell).unwrap();
        assert!(
            script.contains("bridge"),
            "{shell} completion missing `harness bridge` subcommand"
        );
    }

    assert_eq!(
        facets_tui::facet_macro_domain_pill("spatial-3d/dcc/maya"),
        "3d-dcc"
    );
    assert_eq!(
        facets_tui::facet_macro_domain_pill("engineering/cad/parametric"),
        "engineering"
    );
    assert_eq!(
        facets_tui::facet_macro_domain_pill("code/game/unreal"),
        "game"
    );
    assert_eq!(
        facets_tui::facet_macro_domain_pill("code/security/reverse-engineering"),
        "security-re"
    );
    assert_eq!(
        facets_tui::facet_macro_domain_pill("office/document/ooxml"),
        "office"
    );
    assert_eq!(
        facets_tui::facet_macro_domain_pill("research/science/physics-quantum"),
        "science-data"
    );

    // Review fix #3: PreToolUse `force_ask` gates non-dry-run bridge wire/install/remove in MCP & shell,
    // and MCP `locaility_harness` advertises `bridge_install` and defaults mutating bridge calls to `dry_run: true`.
    let defs_str = tools_harness::definitions().to_string();
    assert!(
        defs_str.contains("\"bridge_install\""),
        "MCP schema missing bridge_install"
    );
    assert!(tools_harness::is_mutating_call(
        &json!({"action": "bridge_install"})
    ));

    assert!(
        crate::hooks::harness_match::harness_install_approval_needed(
            "locaility_harness",
            &json!({"action": "bridge_install", "bridge": "blender-mcp", "dry_run": false}),
            &json!({}),
        )
        .is_some(),
        "MCP bridge_install with dry_run=false must trigger PreToolUse approval"
    );
    assert!(
        crate::hooks::harness_match::harness_install_approval_needed(
            "locaility_harness",
            &json!({"action": "bridge_wire", "bridge": "blender-mcp", "dry_run": true}),
            &json!({}),
        )
        .is_none(),
        "MCP bridge_wire dry_run=true must not prompt"
    );
    assert!(
        crate::hooks::harness_match::harness_install_approval_needed(
            "Bash",
            &json!({"command": "locaility harness bridge install blender-mcp --yes"}),
            &json!({}),
        )
        .is_some(),
        "shell bridge install must trigger PreToolUse approval"
    );
    assert!(
        crate::hooks::harness_match::harness_install_approval_needed(
            "Bash",
            &json!({"command": "locaility harness bridge wire blender-mcp --dry-run"}),
            &json!({}),
        )
        .is_none(),
        "shell bridge wire --dry-run must not prompt"
    );

    let _ = fs::remove_dir_all(&dir);
}
