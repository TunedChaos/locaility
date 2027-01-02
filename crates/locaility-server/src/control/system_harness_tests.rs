// crates/locaility-server/src/control/system_harness_tests.rs
//! Task 8 integration and unit tests covering dynamic hook harness matching,
//! `SessionStart` weekly intel radar notices, declarative `McpFormat` TOML/JSON
//! migration, `doctor` active/auto-pool & intel-cache checks, and
//! `/admin/control/system` auto-pool, advisor, audit, and zero-sudo install guards.

use std::fs;

use serde_json::{json, Value};

use super::api_tests::{get_json, post_json, start_fixture};
use crate::harness::intel_sync::{
    write_verified_harness_intel, HarnessIntelBundle, HarnessUpgradeNotice, UPSTREAM_HARNESS_ATTR,
};
use crate::harness::migrate_apply::{apply_inventory, ApplyOptions};
use crate::harness::wire;
use crate::hooks::antigravity::evaluate_antigravity;
use crate::hooks::eval::{evaluate_hook, HookEvent, HookOpts};
use crate::hooks::harness_match::match_harness_pass_cmd;

async fn get_sys(base_url: &str) -> (u16, Value) {
    get_json(base_url, "/admin/control/system").await
}

async fn post_sys(base_url: &str, body: &Value) -> (u16, Value) {
    post_json(base_url, "/admin/control/system", body).await
}

#[test]
fn hook_harness_matcher_recognizes_harness_run_and_catalog_clis_while_ignoring_non_exec_commands() {
    let dir = std::env::temp_dir().join("locaility-hook-harness-match");
    let _ = fs::remove_dir_all(&dir);
    let dropins = dir.join("harnesses.d");
    fs::create_dir_all(&dropins).unwrap();
    fs::write(
        dropins.join("custom.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [{
                "id": "my-custom-cli",
                "footprint": "custom",
                "fit": "custom",
                "binaries": ["my-custom-bin"],
                "config_path": dir.join("custom.env").to_str().unwrap(),
                "wire_strategy": "env_profile",
                "run_template": "my-custom-bin --model {model} {prompt}",
                "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": false, "skills": false, "mcp": false, "custom_agents": false, "weak_tool_call_fallback": true}
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("config.json"),
        json!({"harness": {"id": "auto"}, "hooks": {"enforcement": "enforce"}}).to_string(),
    )
    .unwrap();

    // Execution invocations across locaility harness run, 44 catalog CLIs, and custom drop-ins match!
    assert_eq!(
        match_harness_pass_cmd("locaility harness run \"fix parser\"", &dir).as_deref(),
        Some("harness-run")
    );
    assert_eq!(
        match_harness_pass_cmd("codex exec --model qwen3-coder \"add unit test\"", &dir).as_deref(),
        Some("codex")
    );
    assert_eq!(
        match_harness_pass_cmd("codewhale --prompt \"refactor module\"", &dir).as_deref(),
        Some("codewhale")
    );
    assert_eq!(
        match_harness_pass_cmd("my-custom-bin --model qwen3-4b \"patch bug\"", &dir).as_deref(),
        Some("my-custom-cli")
    );

    // Management, dry-run, help, version, login, and mcp subcommands do NOT count as local passes!
    for non_exec in [
        "codex --version",
        "opencode --help",
        "claude mcp list",
        "goose login",
        "locaility harness run --dry-run \"test\"",
        "locaility harness list --json",
    ] {
        assert_eq!(
            match_harness_pass_cmd(non_exec, &dir),
            None,
            "must ignore non-execution command: {non_exec}"
        );
    }

    // SessionStart surfaces weekly intel radar upgrade & graveyard notices!
    write_verified_harness_intel(
        &dir,
        &HarnessIntelBundle {
            schema_version: 1,
            fetched_at_epoch: 1_780_000_000,
            attribution: UPSTREAM_HARNESS_ATTR.to_string(),
            newly_graveyard_installed: vec!["roo-code".to_string()],
            top_uninstalled_upgrade: Some(HarnessUpgradeNotice {
                id: "codewhale".to_string(),
                name: "CodeWhale".to_string(),
                score: 92.5,
                fit: "Rust sandboxed CLI".to_string(),
                preview_cmd: "locaility harness select codewhale --dry-run".to_string(),
            }),
            ..HarnessIntelBundle::default()
        },
    )
    .unwrap();

    let ag_start = evaluate_antigravity(
        Some(HookEvent::SessionStart),
        &json!({"conversationId": "c1"}),
        &dir,
        &HookOpts::default(),
    );
    let ag_txt = ag_start.to_string();
    assert!(
        ag_txt.contains("codewhale"),
        "expected radar notice in SessionStart: {ag_txt}"
    );
    assert!(
        ag_txt.contains("roo-code"),
        "expected graveyard notice in SessionStart: {ag_txt}"
    );

    // PostToolUse marks local_pass_ran when `locaility harness run` executes!
    let post = evaluate_hook(
        HookEvent::PostToolUse,
        &json!({
            "session_id": "s1",
            "tool_name": "Bash",
            "tool_input": {"command": "locaility harness run \"implement parser\""}
        }),
        &dir,
        &HookOpts::default(),
    );
    assert_eq!(post["session_state"]["local_pass_ran"], json!(true));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn declarative_migrate_mcp_supports_toml_mcp_servers_for_codex_without_leaking_secrets() {
    let base = std::env::temp_dir().join("locaility-migrate-toml-codex");
    let _ = fs::remove_dir_all(&base);
    let src_home = base.join("src_home");
    let state_dir = base.join("state");
    let dropins = state_dir.join("harnesses.d");
    fs::create_dir_all(&dropins).unwrap();
    fs::create_dir_all(src_home.join(".claude")).unwrap();

    // Seed a source Claude `.claude.json` with an MCP server containing a secret token!
    fs::write(
        src_home.join(".claude.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "gh-srv": {
                    "command": "npx",
                    "args": ["-y", "@modelcontextprotocol/server-github"],
                    "env": {
                        "GITHUB_PERSONAL_ACCESS_TOKEN": "ghp_super_secret_do_not_copy_123456",
                        "LOG_LEVEL": "info"
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let codex_toml = base.join("codex-config.toml");
    fs::write(&codex_toml, "model = \"o3\"\n").unwrap();
    fs::write(
        dropins.join("codex-override.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [{
                "id": "codex",
                "footprint": "test",
                "fit": "test",
                "binaries": ["codex"],
                "config_path": codex_toml.to_str().unwrap(),
                "wire_strategy": "toml_codex",
                "mcp_format": "toml_mcp_servers",
                "mcp_config_path": codex_toml.to_str().unwrap(),
                "run_template": "codex exec {prompt}",
                "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": true, "rules": true, "skills": true, "mcp": true, "custom_agents": false, "weak_tool_call_fallback": false}
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let inv = crate::harness::migrate_scan::scan_inventory_home("codex", &[], &src_home);
    assert_eq!(inv.mcp.len(), 1);

    let entries = crate::harness::load_harnesses(&state_dir).unwrap();
    let codex_entry = entries.iter().find(|e| e.id == "codex").unwrap();
    let only = vec!["mcp".to_string()];
    let rep = apply_inventory(
        &inv,
        codex_entry,
        &ApplyOptions {
            copy_skills: false,
            dry_run: false,
            only: &only,
        },
    )
    .unwrap();
    assert!(
        !rep.warnings.iter().any(|w| w.contains("no MCP migration")),
        "warnings: {:?}",
        rep.warnings
    );

    let toml_txt = fs::read_to_string(&codex_toml).unwrap();
    assert!(toml_txt.contains("model = \"o3\""));
    assert!(toml_txt.contains("gh-srv"));
    assert!(toml_txt.contains("server-github"));
    assert!(
        !toml_txt.contains("ghp_super_secret_do_not_copy_123456"),
        "secret value must NEVER be written to migrated TOML:\n{toml_txt}"
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn doctor_checks_auto_pool_and_detects_tampered_intel_cache() {
    let dir = std::env::temp_dir().join(format!(
        "locaility-doctor-harness-intel-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&json!({
            "runtime": "static",
            "gateway": {"host": "127.0.0.1", "port": 29878},
            "harness": {"id": "everything-claude-code"}
        }))
        .unwrap(),
    )
    .unwrap();

    // 1. Graveyard-flagged active harness is caught by doctor!
    let checks1 = crate::doctor::collect(&dir);
    let h_chk = checks1
        .iter()
        .find(|c| c.id == "harness_health")
        .expect("doctor must emit harness_health check");
    assert_eq!(h_chk.status, "fail");
    assert!(h_chk.detail.contains("graveyard"));

    // 2. Write valid harness_intel.json then tamper with it -> intel_cache check warns!
    write_verified_harness_intel(
        &dir,
        &HarnessIntelBundle {
            schema_version: 1,
            fetched_at_epoch: 1_780_000_000,
            attribution: UPSTREAM_HARNESS_ATTR.to_string(),
            ..HarnessIntelBundle::default()
        },
    )
    .unwrap();
    fs::write(dir.join("harness_intel.json"), "{\"tampered\":true}").unwrap();
    let checks2 = crate::doctor::collect(&dir);
    let i_chk = checks2
        .iter()
        .find(|c| c.id == "intel_cache")
        .expect("doctor must emit intel_cache check");
    assert_eq!(i_chk.status, "warn");

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn admin_system_api_supports_auto_mode_exclude_recommend_compare_audit_and_refuses_sudo_installs(
) {
    let fx = start_fixture(
        "harness-system-api",
        Some(json!({
            "gateway": {
                "host": "127.0.0.1",
                "port": 29879,
                "admin_token_env": "LOCAILITY_TEST_SYS_HARNESS_UNSET_TOKEN"
            },
            "harness": {"id": "auto", "exclude": []}
        })),
        None,
    )
    .await;

    // Override a test harness requiring a bogus sudo-only prerequisite + a wired harness in temp dir!
    let dropins = fx.dir.join("harnesses.d");
    fs::create_dir_all(&dropins).unwrap();
    let open_cfg = fx.dir.join("opencode.json");
    let bin_dir = fx.dir.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let mock_open = bin_dir.join("mock-open-api");
    fs::write(&mock_open, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&mock_open, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(
        dropins.join("api.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [
                {
                    "id": "opencode",
                    "tier": "recommended",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["mock-open-api"],
                    "extra_dirs": [bin_dir.to_str().unwrap()],
                    "config_path": open_cfg.to_str().unwrap(),
                    "wire_strategy": "json_opencode",
                    "run_template": "mock-open-api {model} {prompt}",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": true, "rules": true, "skills": true, "mcp": true, "custom_agents": true, "weak_tool_call_fallback": false}
                },
                {
                    "id": "sudo-bound-cli",
                    "tier": "community",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["nonexistent-sudo-cli-xyz"],
                    "prereqs": ["docker"],
                    "install_cmd": "sudo apt-get install -y nonexistent-sudo-cli-xyz",
                    "config_path": fx.dir.join("sudo.env").to_str().unwrap(),
                    "wire_strategy": "env_profile",
                    "run_template": "nonexistent-sudo-cli-xyz {prompt}",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": false, "skills": false, "mcp": false, "custom_agents": false, "weak_tool_call_fallback": false}
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let cfg_val = crate::cli_kit::load_config_json(&fx.dir);
    let entries = crate::harness::load_harnesses(&fx.dir).unwrap();
    wire::sync_harness_config(
        entries.iter().find(|e| e.id == "opencode").unwrap(),
        &cfg_val,
        false,
    )
    .unwrap();

    // 1. GET /admin/control/system includes enriched catalog, auto_pool, and graveyard!
    let (st, snap) = get_sys(&fx.base_url).await;
    assert_eq!(st, 200);
    assert_eq!(snap["harnesses"]["mode"], json!("auto"));
    assert!(snap["harnesses"]["catalog"].as_array().unwrap().len() >= 44);
    assert!(snap["harnesses"]["auto_pool"]
        .as_array()
        .unwrap()
        .contains(&json!("opencode")));

    // 2. POST harness_select with auto + exclude updates config.json!
    let (sel_st, sel_body) = post_sys(
        &fx.base_url,
        &json!({
            "action": "harness_select",
            "harness": "auto",
            "exclude": ["aider"],
            "dry_run": false
        }),
    )
    .await;
    assert_eq!(sel_st, 200, "harness_select failed: {sel_body}");
    assert_eq!(sel_body["mode"], json!("auto"));
    let (_, snap2) = get_sys(&fx.base_url).await;
    assert_eq!(snap2["harnesses"]["exclude"], json!(["aider"]));

    // 3. POST harness_recommend and harness_compare work cleanly!
    let (rec_st, rec_body) = post_sys(
        &fx.base_url,
        &json!({"action": "harness_recommend", "open_source_only": true}),
    )
    .await;
    assert_eq!(rec_st, 200);
    assert!(rec_body["recommendation"]["id"].is_string());

    let (cmp_st, cmp_body) = post_sys(
        &fx.base_url,
        &json!({"action": "harness_compare", "harnesses": ["opencode", "cecli", "everything-claude-code"]}),
    )
    .await;
    assert_eq!(cmp_st, 200);
    assert_eq!(cmp_body["rows"].as_array().unwrap().len(), 2);
    assert_eq!(cmp_body["graveyard_warnings"].as_array().unwrap().len(), 1);

    // 4. POST harness_audit inspects a temp project directory!
    let proj = fx.dir.join("sample-proj");
    fs::create_dir_all(&proj).unwrap();
    fs::write(proj.join("AGENTS.md"), "# Sample Briefing\n").unwrap();
    let (aud_st, aud_body) = post_sys(
        &fx.base_url,
        &json!({"action": "harness_audit", "project": proj.to_str().unwrap(), "dry_run": true}),
    )
    .await;
    assert_eq!(aud_st, 200);
    assert_eq!(aud_body["agents_md_present"], json!(true));

    // 5. POST harness_install refuses sudo-requiring commands cleanly without hanging!
    let (ins_st, ins_body) = post_sys(
        &fx.base_url,
        &json!({"action": "harness_install", "harness": "sudo-bound-cli", "dry_run": false}),
    )
    .await;
    assert_eq!(ins_st, 200);
    assert_eq!(ins_body["ok"], json!(false));
    assert_eq!(ins_body["requires_sudo"], json!(true));
    assert!(ins_body["cli_fallback_cmd"]
        .as_str()
        .unwrap()
        .contains("locaility harness select sudo-bound-cli"));
}

#[tokio::test]
async fn admin_system_api_exposes_blind_secrets_pty_install_dismiss_and_auto_default_model() {
    let fx = start_fixture(
        "harness-pty-secrets-api",
        Some(json!({
            "gateway": {
                "host": "127.0.0.1",
                "port": 29881,
                "admin_token_env": "LOCAILITY_TEST_PTY_SECRETS_UNSET_TOKEN"
            },
            "default_model": "auto",
            "models": {"qwen4": {"context": 32768}},
            "harness": {"id": "auto", "exclude": []}
        })),
        None,
    )
    .await;

    // 1. Write-only secret_set / secret_list / secret_delete over /admin/control/system
    let (bad_st, _) = post_sys(
        &fx.base_url,
        &json!({"action": "secret_set", "name": "SUDO_PASSWORD", "value": "nope", "dry_run": false}),
    )
    .await;
    assert!(bad_st >= 400, "SUDO_PASSWORD must be rejected");

    let secret_raw = "hf_ui_vault_secret_88776655";
    let (set_st, set_body) = post_sys(
        &fx.base_url,
        &json!({"action": "secret_set", "name": "HF_TOKEN", "value": secret_raw, "dry_run": false}),
    )
    .await;
    assert_eq!(set_st, 200, "secret_set failed: {set_body}");
    assert!(!set_body.to_string().contains(secret_raw));

    let (sys_st, sys_snap) = get_sys(&fx.base_url).await;
    assert_eq!(sys_st, 200);
    assert!(!sys_snap.to_string().contains(secret_raw));
    let sec_items = sys_snap["harnesses"]["secrets"]["items"]
        .as_array()
        .expect("expected harnesses.secrets.items array");
    assert!(sec_items.iter().any(|i| i["name"] == "HF_TOKEN"));

    // 2. Dismiss recommendation endpoint persists and exposes dismissed_recommendations
    let (dis_st, dis_body) = post_sys(
        &fx.base_url,
        &json!({"action": "harness_dismiss_recommendation", "harness": "aider", "dry_run": false}),
    )
    .await;
    assert_eq!(dis_st, 200, "dismiss failed: {dis_body}");
    assert_eq!(dis_body["dismissed_recommendations"], json!(["aider"]));

    // 3. default_model = "auto" promotes "auto" to index 0 when wiring a harness
    let env_out = fx.dir.join("auto-default.env");
    let dropins = fx.dir.join("harnesses.d");
    fs::create_dir_all(&dropins).unwrap();
    let script_path = fx.dir.join("quick-pty-install.sh");
    fs::write(
        &script_path,
        "#!/bin/sh\nprintf 'installing mock-ui-cli\\n'\nexit 0\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(
        dropins.join("ui_pty.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [{
                "id": "mock-ui-cli",
                "name": "Mock UI CLI",
                "tier": "verified",
                "footprint": "tiny",
                "fit": "ui pty test",
                "binaries": ["sh"],
                "prereqs": [],
                "install_cmd": script_path.to_str().unwrap(),
                "install_cmd_windows": "echo installing mock-ui-cli",
                "config_path": env_out.to_str().unwrap(),
                "wire_strategy": "env_profile",
                "run_template": "sh -c {prompt}",
                "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": false, "skills": false, "mcp": false, "custom_agents": false, "weak_tool_call_fallback": false}
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let (pty_st, pty_body) = post_sys(
        &fx.base_url,
        &json!({"action": "harness_pty_start", "harness": "mock-ui-cli", "install_prereqs": false, "dry_run": false}),
    )
    .await;
    assert_eq!(pty_st, 200, "harness_pty_start failed: {pty_body}");
    let sid = pty_body["session_id"].as_str().unwrap().to_string();

    for _ in 0..100 {
        let (st_code, st_body) = post_sys(
            &fx.base_url,
            &json!({"action": "harness_pty_status", "session_id": sid, "since_seq": 0, "dry_run": true}),
        )
        .await;
        assert_eq!(st_code, 200);
        if st_body["status"] == "succeeded" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let wired_env = fs::read_to_string(&env_out).expect("expected auto-wired env file");
    assert!(
        wired_env.contains("OPENAI_MODEL=\"auto\"") || wired_env.contains("MODEL=\"auto\""),
        "expected default_model='auto' to wire 'auto' as primary model, got:\n{wired_env}"
    );

    let (del_st, _) = post_sys(
        &fx.base_url,
        &json!({"action": "secret_delete", "name": "HF_TOKEN", "dry_run": false}),
    )
    .await;
    assert_eq!(del_st, 200);
}
