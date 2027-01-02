// crates/locaility-cli/src/mcp/pty_session_security_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Ephemeral sudo agent blocking, blind MCP secret listing, and proprietary
//! license consent tests for interactive PTY harness installation.

use std::fs;
#[cfg(unix)]
use std::time::{Duration, Instant};

use serde_json::json;

#[cfg(unix)]
use crate::harness::pty_prompts::{InputSource, InstallerPromptState};
#[cfg(unix)]
use crate::harness::pty_session::{
    InstallSessionManager, SendInputReq, SessionStatus, StartSessionOpts,
};
use crate::kit::test_env::unique_temp_dir;
#[cfg(unix)]
use crate::secrets_store::list_vault_entries;
use crate::secrets_store::{store_vault_entry_with_provider, KeyringProvider};

struct LocalOnlyKeyring;
impl KeyringProvider for LocalOnlyKeyring {
    fn tool_name(&self) -> Option<&str> {
        None
    }
    fn is_available(&self) -> bool {
        false
    }
    fn store(&self, _: &str, _: &str) -> Result<(), String> {
        Err("disabled".into())
    }
    fn lookup(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn delete(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
}

#[cfg(unix)]
#[test]
fn unix_pty_ephemeral_sudo_blocks_agent_and_allows_human_without_persisting() {
    let dir = unique_temp_dir("locaility-pty-sudo");
    fs::create_dir_all(dir.join("harnesses.d")).unwrap();
    let cfg_target = dir.join("sudo-agent.env");
    let script_path = dir.join("mock-sudo.sh");

    let script = "#!/bin/sh\n\
        stty -echo 2>/dev/null || true\n\
        printf '[sudo] password for tester: '\n\
        read pw\n\
        stty echo 2>/dev/null || true\n\
        printf '\\n'\n\
        if [ \"$pw\" = \"ephemeral_pw_4321\" ]; then exit 0; fi\n\
        exit 1\n";
    fs::write(&script_path, script).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let dropin = json!({
        "harnesses": [{
            "id": "mock-sudo-cli",
            "name": "Mock Sudo CLI",
            "tier": "community",
            "protocol": "openai",
            "footprint": "tiny",
            "fit": "mock sudo test",
            "binaries": ["sh"],
            "prereqs": [],
            "config_path": cfg_target.display().to_string(),
            "install_cmd": script_path.display().to_string(),
            "run_template": "sh -c {prompt}",
            "wire_strategy": "env_profile",
            "capabilities": {
                "multi_model": true,
                "non_interactive": true,
                "read_only_agent": false,
                "rules": false,
                "skills": false,
                "mcp": false,
                "custom_agents": false,
                "weak_tool_call_fallback": false
            }
        }]
    });
    fs::write(
        dir.join("harnesses.d").join("mock_sudo.json"),
        serde_json::to_vec_pretty(&dropin).unwrap(),
    )
    .unwrap();
    fs::write(dir.join("config.json"), b"{}\n").unwrap();

    let mgr = InstallSessionManager::new();
    let started = mgr
        .start_session(
            &dir,
            StartSessionOpts {
                harness_id: "mock-sudo-cli".to_string(),
                install_prereqs: false,
                auto_answer_routine: false,
                accept_license: false,
            },
        )
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut saw_sudo = false;
    while Instant::now() < deadline {
        let snap = mgr.status(&started.session_id, 0).unwrap();
        if matches!(
            snap.prompt_state,
            InstallerPromptState::EphemeralSudo { .. }
        ) {
            saw_sudo = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    assert!(saw_sudo, "expected EphemeralSudo prompt state");

    let agent_res = mgr.send_input(
        &dir,
        &started.session_id,
        SendInputReq {
            source: InputSource::Agent,
            text: Some("ephemeral_pw_4321".to_string()),
            secret_ref: None,
            ephemeral_secret: true,
        },
    );
    assert!(
        agent_res.is_err(),
        "Agent input on EphemeralSudo prompt must fail closed"
    );

    mgr.send_input(
        &dir,
        &started.session_id,
        SendInputReq {
            source: InputSource::HumanUi,
            text: Some("ephemeral_pw_4321".to_string()),
            secret_ref: None,
            ephemeral_secret: true,
        },
    )
    .expect("HumanUi ephemeral sudo input must succeed");

    let mut done = None;
    while Instant::now() < deadline {
        let snap = mgr.status(&started.session_id, 0).unwrap();
        if snap.status == SessionStatus::Succeeded || snap.status == SessionStatus::Failed {
            done = Some(snap);
            break;
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    let snap = done.expect("sudo session timed out");
    assert_eq!(snap.status, SessionStatus::Succeeded);
    let transcript: String = snap.chunks.iter().map(|c| c.text.as_str()).collect();
    assert!(!transcript.contains("ephemeral_pw_4321"));
    assert!(list_vault_entries(&dir).is_empty());
    assert!(!dir.join("secrets.vault.json").exists());

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn mcp_locaility_harness_tool_lists_secrets_blindly_and_respects_read_only() {
    let dir = unique_temp_dir("locaility-mcp-harness");
    store_vault_entry_with_provider(&dir, "HF_TOKEN", "hf_super_secret_9999", &LocalOnlyKeyring)
        .unwrap();

    let list_req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}});
    let list_resp = crate::mcp::handle_request(&list_req, &dir, None)
        .await
        .unwrap();
    let tools = list_resp["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "locaility_harness"));

    let sec_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "locaility_harness",
            "arguments": {"action": "secret_names"}
        }
    });
    let sec_resp = crate::mcp::handle_request(&sec_req, &dir, None)
        .await
        .unwrap();
    let raw = sec_resp.to_string();
    assert!(raw.contains("HF_TOKEN"));
    assert!(!raw.contains("hf_super_secret_9999"));

    let ro_req = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "locaility_harness",
            "arguments": {"action": "install_start", "harness": "aider"}
        }
    });
    let ro_resp = crate::mcp::handle_request_with_opts(&ro_req, &dir, true, None)
        .await
        .unwrap();
    assert_eq!(ro_resp["result"]["isError"], json!(true));

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn pty_start_session_gates_proprietary_harness_until_license_accepted() {
    let dir = unique_temp_dir("pty_license_gate");
    fs::create_dir_all(dir.join("harnesses.d")).unwrap();
    fs::write(
        dir.join("harnesses.d").join("mock_prop.json"),
        serde_json::to_vec_pretty(&json!({
            "harnesses": [{
                "id": "mock-prop-cli",
                "name": "Mock Proprietary CLI",
                "tier": "verified",
                "protocol": "openai",
                "footprint": "tiny",
                "fit": "mock proprietary test",
                "binaries": ["sh"],
                "prereqs": [],
                "config_path": dir.join("mock_prop.env").to_string_lossy(),
                "install_cmd": "printf 'installed\\n'",
                "install_cmd_windows": "echo installed",
                "run_template": "sh -c {prompt}",
                "wire_strategy": "env_profile",
                "capabilities": {
                    "multi_model": true,
                    "non_interactive": true,
                    "read_only_agent": false,
                    "rules": true,
                    "skills": false,
                    "mcp": false,
                    "custom_agents": false,
                    "weak_tool_call_fallback": false
                },
                "rubric": { "license_class": "proprietary" },
                "licensing": {
                    "spdx_id": "LicenseRef-Proprietary",
                    "copyright_owner": "Acme Corp",
                    "license_url": "https://example.com/terms",
                    "redistribution_policy": "user_fetched_only",
                    "tos_notice": "Proprietary commercial CLI governed by Acme Terms."
                }
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(dir.join("config.json"), b"{}\n").unwrap();

    let mgr = InstallSessionManager::new();
    let blocked = mgr.start_session(
        &dir,
        StartSessionOpts {
            harness_id: "mock-prop-cli".to_string(),
            install_prereqs: false,
            auto_answer_routine: false,
            accept_license: false,
        },
    );
    let err = blocked.expect_err("proprietary PTY install without consent must fail closed");
    assert!(
        err.contains("license_consent_required"),
        "expected license_consent_required error, got: {err}"
    );

    let mcp_blocked = crate::mcp::handle_request(
        &json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "locaility_harness",
                "arguments": {"action": "install_start", "harness": "mock-prop-cli"}
            }
        }),
        &dir,
        None,
    )
    .await
    .unwrap();
    assert_eq!(mcp_blocked["result"]["isError"], json!(true));
    assert!(mcp_blocked.to_string().contains("license_consent_required"));

    let allowed = mgr
        .start_session(
            &dir,
            StartSessionOpts {
                harness_id: "mock-prop-cli".to_string(),
                install_prereqs: false,
                auto_answer_routine: false,
                accept_license: true,
            },
        )
        .expect("proprietary PTY install with accept_license=true must start");
    let _ = mgr.cancel(&allowed.session_id);
    let _ = fs::remove_dir_all(&dir);
}
