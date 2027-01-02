// crates/locaility-domain/src/harness/portability_tests.rs
//! Unit tests for One-`AGENTS.md` walk-away portability auditing,
//! `--init-bridges`, opt-in MIT external skills installation, and
//! `mcp --advisor` (`uvx agent-harnesses-mcp`) configuration.

use super::*;
use crate::harness::mcp_advisor::{run_advisor_mcp_client_action, ADVISOR_MCP_KEY};
use crate::harness::mcp_clients::McpClientPlatform;

#[test]
fn audit_computes_agents_md_load_matrix_truncation_warnings_and_init_bridges_with_backups() {
    let base = std::env::temp_dir().join("locaility-portability-audit");
    let _ = std::fs::remove_dir_all(&base);
    let state_dir = base.join("state");
    let proj_dir = base.join("proj");
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::create_dir_all(&proj_dir).unwrap();

    // Write a 34 KiB AGENTS.md (> 32 KiB Codex truncation limit) + pre-existing .aider.conf.yml without read:
    let big_agents = format!("# Portable Briefing\n{}\n", "rule line\n".repeat(3500));
    assert!(big_agents.len() > CODEX_DOC_MAX_BYTES);
    std::fs::write(proj_dir.join("AGENTS.md"), &big_agents).unwrap();
    std::fs::write(proj_dir.join(".aider.conf.yml"), "dark-mode: true\n").unwrap();

    // 1. Audit without --init-bridges reports truncation warning and missing bridges.
    let rep1 = audit_project_portability(&state_dir, &proj_dir, false, false).unwrap();
    assert!(rep1.agents_md_present);
    assert!(
        !rep1.truncation_warnings.is_empty(),
        "expected >32 KiB truncation warning"
    );
    assert!(rep1
        .harness_matrix
        .iter()
        .any(|r| r.id == "opencode" && r.loads_agents_md_natively));
    assert!(rep1
        .harness_matrix
        .iter()
        .any(|r| r.id == "claude-code" && r.needs_bridge));
    assert!(!proj_dir.join("CLAUDE.md").exists());

    // 2. --init-bridges --dry-run previews bridge writes without creating files.
    let dry = audit_project_portability(&state_dir, &proj_dir, true, true).unwrap();
    assert!(dry
        .bridge_actions
        .iter()
        .any(|b| b.path.ends_with("CLAUDE.md") && b.action == "would create"));
    assert!(!proj_dir.join("CLAUDE.md").exists());

    // 3. Real --init-bridges creates CLAUDE.md, GEMINI.md, .goosehints and backs up .aider.conf.yml!
    let rep2 = audit_project_portability(&state_dir, &proj_dir, true, false).unwrap();
    assert!(proj_dir.join("CLAUDE.md").is_file());
    assert!(proj_dir.join("GEMINI.md").is_file());
    assert!(proj_dir.join(".goosehints").is_file());
    let aider_txt = std::fs::read_to_string(proj_dir.join(".aider.conf.yml")).unwrap();
    assert!(aider_txt.contains("dark-mode: true"));
    assert!(aider_txt.contains("AGENTS.md"));
    let aider_act = rep2
        .bridge_actions
        .iter()
        .find(|b| b.path.ends_with(".aider.conf.yml"))
        .unwrap();
    assert_eq!(aider_act.action, "updated");
    assert!(aider_act.backup.is_some());
    assert!(rep2.portability_score > rep1.portability_score);

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn skills_installer_lists_ten_mit_skills_enforces_consent_and_preserves_mit_license() {
    assert_eq!(EXTERNAL_MIT_SKILLS.len(), 10);

    let base = std::env::temp_dir().join("locaility-mit-skills");
    let _ = std::fs::remove_dir_all(&base);
    let fixture = base.join("upstream");
    let target = base.join("user-skills");
    std::fs::create_dir_all(fixture.join("claim-check")).unwrap();
    std::fs::write(
        fixture.join("claim-check/SKILL.md"),
        "---\nname: claim-check\n---\nVerify claims.\n",
    )
    .unwrap();
    std::fs::write(fixture.join("LICENSE.txt"), "MIT License - RyanAlberts\n").unwrap();

    // Unapproved non-dry-run install is rejected!
    let rejected = install_external_skills_from_source(
        &["claim-check".to_string()],
        &target,
        Some(&fixture),
        false,
        false,
    );
    assert!(rejected.is_err());
    assert!(!target.join("claim-check/SKILL.md").exists());

    // Dry-run writes nothing even when unapproved.
    let dry = install_external_skills_from_source(
        &["claim-check".to_string()],
        &target,
        Some(&fixture),
        false,
        true,
    )
    .unwrap();
    assert_eq!(dry[0].action, "would install");
    assert!(!target.join("claim-check/SKILL.md").exists());

    // Approved install copies SKILL.md into user target dir and preserves MIT LICENSE.txt!
    let installed = install_external_skills_from_source(
        &["claim-check".to_string()],
        &target,
        Some(&fixture),
        true,
        false,
    )
    .unwrap();
    assert_eq!(installed[0].action, "installed");
    assert!(installed[0].license_preserved);
    assert!(target.join("claim-check/SKILL.md").is_file());
    let lic = std::fs::read_to_string(target.join("claim-check/LICENSE.txt")).unwrap();
    assert!(lic.contains("MIT"));

    // Remove cleans up user skill dir cleanly.
    let removed = remove_external_skills(&["claim-check".to_string()], &target, false).unwrap();
    assert_eq!(removed[0].action, "removed");
    assert!(!target.join("claim-check").exists());

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn mcp_advisor_wires_checks_and_removes_agent_harnesses_mcp_across_json_and_toml_clients() {
    let home = std::env::temp_dir().join("locaility-mcp-advisor-test");
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
    std::fs::create_dir_all(home.join(".codex")).unwrap();

    // Seed existing locaility MCP entry to ensure we preserve sibling servers!
    std::fs::write(
        home.join(".gemini/config/mcp_config.json"),
        r#"{"mcpServers":{"locaility":{"command":"locaility-gateway","args":["mcp"]}}}"#,
    )
    .unwrap();
    std::fs::write(
        home.join(".codex/config.toml"),
        "[mcp_servers.locaility]\ncommand = \"locaility-gateway\"\nargs = [\"mcp\"]\n",
    )
    .unwrap();

    for plat in [McpClientPlatform::Antigravity, McpClientPlatform::Codex] {
        // Dry-run does not modify file
        let dry = run_advisor_mcp_client_action(plat, &home, None, "install", true).unwrap();
        assert_eq!(dry["action"], "update");
        let chk_before = run_advisor_mcp_client_action(plat, &home, None, "check", false).unwrap();
        assert_ne!(chk_before["status"], "ok");

        // Install adds agent-harnesses (`uvx agent-harnesses-mcp`) while keeping locaility!
        let ins = run_advisor_mcp_client_action(plat, &home, None, "install", false).unwrap();
        assert_eq!(ins["action"], "update");
        let chk_ok = run_advisor_mcp_client_action(plat, &home, None, "check", false).unwrap();
        assert_eq!(chk_ok["status"], "ok");

        // Idempotent second install
        let ins2 = run_advisor_mcp_client_action(plat, &home, None, "install", false).unwrap();
        assert_eq!(ins2["action"], "unchanged");
    }

    let agy_txt = std::fs::read_to_string(home.join(".gemini/config/mcp_config.json")).unwrap();
    assert!(agy_txt.contains(ADVISOR_MCP_KEY));
    assert!(agy_txt.contains("agent-harnesses-mcp"));
    assert!(agy_txt.contains("locaility-gateway"));

    let codex_txt = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(
        codex_txt.contains("[mcp_servers.agent-harnesses]")
            || codex_txt.contains("\"agent-harnesses\"")
    );
    assert!(codex_txt.contains("agent-harnesses-mcp"));
    assert!(codex_txt.contains("locaility-gateway"));

    // Remove leaves locaility intact
    let rem =
        run_advisor_mcp_client_action(McpClientPlatform::Antigravity, &home, None, "remove", false)
            .unwrap();
    assert_eq!(rem["action"], "remove");
    let agy_after = std::fs::read_to_string(home.join(".gemini/config/mcp_config.json")).unwrap();
    assert!(!agy_after.contains(ADVISOR_MCP_KEY));
    assert!(agy_after.contains("locaility-gateway"));

    let _ = std::fs::remove_dir_all(&home);
}
