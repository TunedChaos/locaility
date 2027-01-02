// crates/locaility-domain/src/harness/mcp_clients_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `gateway/src/harness/mcp_clients.rs` across all seven client platforms.

use super::*;
use crate::kit::test_env::unique_temp_dir;

#[test]
fn wires_checks_and_removes_across_all_seven_harnesses_global_and_project() {
    let dir = unique_temp_dir("locaility-mcp-clients");
    let home = dir.join("home");
    let proj = dir.join("proj");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&proj).unwrap();

    // Seed OpenCode JSONC with comments + trailing comma and Codex TOML with existing table.
    fs::write(
        proj.join("opencode.jsonc"),
        "// comment\n{\n  \"theme\": \"dark\",\n}\n",
    )
    .unwrap();
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::write(
        home.join(".codex/config.toml"),
        "model = \"gpt-5\"\n\n[mcp_servers.existing]\ncommand = \"npx\"\n",
    )
    .unwrap();

    for p in McpClientPlatform::all() {
        for proj_opt in [None, Some(proj.as_path())] {
            let dry = run_mcp_client_action(*p, &home, proj_opt, "install", false, true).unwrap();
            assert_eq!(dry["dry_run"], true);

            let inst = run_mcp_client_action(*p, &home, proj_opt, "install", false, false).unwrap();
            assert!(matches!(
                inst["action"].as_str(),
                Some("create" | "update" | "unchanged")
            ));

            let chk = run_mcp_client_action(*p, &home, proj_opt, "check", false, false).unwrap();
            assert_eq!(chk["status"], "ok", "platform {} failed: {chk}", p.id());

            // Verify Copilot root keys: project -> servers, global -> mcpServers.
            if *p == McpClientPlatform::Copilot {
                let expected_key = if proj_opt.is_some() {
                    "servers"
                } else {
                    "mcpServers"
                };
                assert_eq!(chk["root_key"], expected_key);
            }

            // Idempotent re-install.
            let again =
                run_mcp_client_action(*p, &home, proj_opt, "install", false, false).unwrap();
            assert_eq!(again["action"], "unchanged");
        }
    }

    // Verify Antigravity missing_eager and ACP safe mode, plus Claude missing_always_load.
    fs::write(
        home.join(".gemini/config/mcp_config.json"),
        r#"{"mcpServers":{"locaility":{"command":"locaility-gateway","args":["mcp"]}}}"#,
    )
    .unwrap();
    let agy_lazy = run_mcp_client_action(
        McpClientPlatform::Antigravity,
        &home,
        None,
        "check",
        false,
        false,
    )
    .unwrap();
    assert_eq!(agy_lazy["status"], "missing_eager");
    let agy_acp = run_mcp_client_action(
        McpClientPlatform::Antigravity,
        &home,
        None,
        "check",
        true,
        false,
    )
    .unwrap();
    assert_eq!(agy_acp["status"], "ok");

    fs::write(
        home.join(".claude.json"),
        r#"{"mcpServers":{"locaility":{"command":"locaility-gateway","args":["mcp"]}}}"#,
    )
    .unwrap();
    let claude_no_al = run_mcp_client_action(
        McpClientPlatform::Claude,
        &home,
        None,
        "check",
        false,
        false,
    )
    .unwrap();
    assert_eq!(claude_no_al["status"], "missing_always_load");

    // Verify Codex preserved unrelated settings and clean removal.
    let codex_rm = run_mcp_client_action(
        McpClientPlatform::Codex,
        &home,
        None,
        "remove",
        false,
        false,
    )
    .unwrap();
    assert_eq!(codex_rm["action"], "remove");
    let codex_txt = fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(codex_txt.contains("gpt-5") && codex_txt.contains("existing"));
    assert!(!codex_txt.contains("locaility-gateway"));

    let _ = fs::remove_dir_all(&dir);
}
