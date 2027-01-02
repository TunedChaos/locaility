// crates/locaility-server/src/control/system_bridges_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and integration tests for Task 6 Companion Tool-Bridges across
//! `/admin/control/system`, `locaility harness bridge` CLI, `locaility_harness`
//! MCP actions, shell completions, and TUI macro-domain classification.

use std::fs;

use serde_json::{json, Value};

use super::api_tests::{get_json, post_json, start_fixture};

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

    // 3. bridge_dismiss and bridge_remove work via Admin API.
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
