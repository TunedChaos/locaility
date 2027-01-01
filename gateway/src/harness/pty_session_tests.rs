// gateway/src/harness/pty_session_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for interactive PTY prompt classification, blind `secret_ref`
//! injection with transcript scrubbing, `EphemeralSudo` agent blocking, and
//! `PreToolUse` `force_ask` gating on `locaility_harness` `install_start`.

use std::fs;
#[cfg(unix)]
use std::time::{Duration, Instant};

use serde_json::json;

#[cfg(unix)]
use super::super::pty_prompts::InputSource;
use super::super::pty_prompts::{classify_installer_prompt, InstallerPromptState};
#[cfg(unix)]
use super::{InstallSessionManager, SendInputReq, SessionStatus, StartSessionOpts};
use crate::hooks::guards::needs_user_approval;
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

#[test]
fn prompt_classifier_distinguishes_sudo_secret_routine_and_user_choice() {
    let sudo_p = classify_installer_prompt("[sudo] password for flyingmongoose: ", true);
    assert!(matches!(
        sudo_p,
        InstallerPromptState::EphemeralSudo {
            agent_input_allowed: false,
            ..
        }
    ));

    let tok_p = classify_installer_prompt("Enter your Hugging Face access token: ", true);
    match tok_p {
        InstallerPromptState::SecretToken {
            suggested_secret_ref,
            agent_raw_input_allowed,
            ..
        } => {
            assert_eq!(suggested_secret_ref.as_deref(), Some("HF_TOKEN"));
            assert!(!agent_raw_input_allowed);
        }
        other => panic!("expected SecretToken, got {other:?}"),
    }

    let telem_p = classify_installer_prompt(
        "Enable anonymous telemetry and usage analytics? [y/N] ",
        false,
    );
    match telem_p {
        InstallerPromptState::RoutineSafe {
            suggested_reply, ..
        } => assert_eq!(suggested_reply, "n"),
        other => panic!("expected RoutineSafe telemetry 'n', got {other:?}"),
    }

    let path_p = classify_installer_prompt("Modify PATH in your shell profile? [Y/n] ", false);
    match path_p {
        InstallerPromptState::RoutineSafe {
            suggested_reply, ..
        } => assert_eq!(suggested_reply, "y"),
        other => panic!("expected RoutineSafe PATH 'y', got {other:?}"),
    }

    let choice_p = classify_installer_prompt("Overwrite existing custom rules file? [y/N] ", false);
    assert!(matches!(
        choice_p,
        InstallerPromptState::UserChoiceRequired { .. }
    ));

    let launch_p = classify_installer_prompt("Start pi now? [Y/n] ", false);
    match launch_p {
        InstallerPromptState::RoutineSafe {
            suggested_reply, ..
        } => assert_eq!(suggested_reply, "n"),
        other => panic!("expected RoutineSafe post-install launch 'n', got {other:?}"),
    }

    let autohand_launch = classify_installer_prompt(
        "Start Autohand now and send it a first message (\"install check\")? [Y/n] ",
        false,
    );
    match autohand_launch {
        InstallerPromptState::RoutineSafe {
            suggested_reply, ..
        } => assert_eq!(suggested_reply, "n"),
        other => panic!("expected RoutineSafe autohand launch 'n', got {other:?}"),
    }

    let pi_path_p =
        classify_installer_prompt("Add ~/.pi/bin to your PATH in ~/.zshrc now? [Y/n] ", false);
    match pi_path_p {
        InstallerPromptState::RoutineSafe {
            suggested_reply, ..
        } => assert_eq!(suggested_reply, "y"),
        other => panic!("expected RoutineSafe pi PATH 'y', got {other:?}"),
    }

    let pi_menu = classify_installer_prompt(
        "Choose an action:\n\n  y    Install Pi (default)\n  n    Do nothing\n",
        true,
    );
    match pi_menu {
        InstallerPromptState::RoutineSafe {
            suggested_reply, ..
        } => assert_eq!(suggested_reply, "y"),
        other => panic!("expected RoutineSafe pi action menu 'y', got {other:?}"),
    }
}

#[test]
fn cli_install_runner_times_out_and_kills_hung_command() {
    let cmd = if cfg!(windows) {
        "ping -n 15 127.0.0.1 >NUL"
    } else {
        "sleep 10"
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let started = std::time::Instant::now();
    let err = super::super::install_timeout::run_cmd_with_augmented_path_timeout(
        cmd,
        path,
        std::time::Duration::from_millis(200),
    )
    .expect_err("hung installer command must fail on timeout");
    assert!(
        err.contains("timed out"),
        "expected timeout message, got: {err}"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "timeout took too long: {:?}",
        started.elapsed()
    );
}

#[cfg(unix)]
#[test]
fn pty_install_session_times_out_when_hung() {
    let dir = unique_temp_dir("locaility-pty-timeout");
    let custom_dir = dir.join("harnesses.d");
    fs::create_dir_all(&custom_dir).unwrap();
    fs::write(
        custom_dir.join("hung-test.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [{
                "id": "hung-cli",
                "name": "Hung CLI",
                "tier": "community",
                "protocol": "openai",
                "footprint": "test",
                "fit": "test",
                "binaries": ["hung-cli"],
                "extra_dirs": [],
                "prereqs": [],
                "config_path": dir.join("hung.env").display().to_string(),
                "install_cmd": "printf 'starting install...\\n'; sleep 15",
                "run_template": "hung-cli {prompt}",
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
        }))
        .unwrap(),
    )
    .unwrap();

    // Point custom drop-in lookup or state_dir catalog overlay: write rules/harnesses.json in state_dir.
    let rules_dir = dir.join("rules");
    fs::create_dir_all(&rules_dir).unwrap();
    fs::copy(
        custom_dir.join("hung-test.json"),
        rules_dir.join("harnesses.json"),
    )
    .unwrap();

    let mgr = InstallSessionManager::new();
    let started = mgr
        .start_session_with_timeout(
            &dir,
            StartSessionOpts {
                harness_id: "hung-cli".to_string(),
                install_prereqs: false,
                auto_answer_routine: true,
                accept_license: true,
            },
            Duration::from_millis(250),
        )
        .expect("start hung pty session");

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut terminal = None;
    while Instant::now() < deadline {
        let snap = mgr.status(&started.session_id, 0).unwrap();
        if !snap.status.is_active() {
            terminal = Some(snap);
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    let snap = terminal.expect("hung PTY session did not terminate within timeout window");
    assert_eq!(snap.status, SessionStatus::Failed);
    let err_msg = snap.error.unwrap_or_default();
    assert!(
        err_msg.contains("timed out"),
        "expected PTY timeout error message, got: {err_msg}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pre_tool_use_requires_approval_on_install_start_and_allows_install_status() {
    let start_args = json!({
        "action": "install_start",
        "harness": "aider",
        "install_prereqs": true
    });
    let ask = needs_user_approval("locaility_harness", &start_args, &json!({}));
    assert!(
        ask.is_some(),
        "locaility_harness install_start must trigger PreToolUse approval prompt"
    );

    let approved =
        needs_user_approval("locaility_harness", &start_args, &json!({"approved": true}));
    assert!(approved.is_none());

    let status_args = json!({
        "action": "install_status",
        "session_id": "pty-1"
    });
    assert!(
        needs_user_approval("locaility_harness", &status_args, &json!({})).is_none(),
        "install_status is read-only and must not prompt"
    );
}

#[cfg(unix)]
#[test]
fn unix_pty_interactive_session_injects_blind_secret_scrubs_echo_and_autowires() {
    let dir = unique_temp_dir("locaility-pty-secret");
    fs::create_dir_all(dir.join("harnesses.d")).unwrap();
    let cfg_target = dir.join("mock-agent.env");
    let script_path = dir.join("mock-installer.sh");
    let out_marker = dir.join("installed-ok.txt");

    // Mock installer echoes everything (worst-case leaky installer!) to prove transcript scrubbing.
    let script = format!(
        "#!/bin/sh\n\
         printf 'Modify PATH in your shell profile? [Y/n] '\n\
         read ans_path\n\
         printf 'PATH_ANS=%s\\n' \"$ans_path\"\n\
         printf 'Enter your API token: '\n\
         read tok\n\
         printf 'ECHOED_TOKEN=%s\\n' \"$tok\"\n\
         if [ \"$tok\" = \"tok_ultra_secret_987654\" ]; then\n\
           printf 'installed' > '{}'\n\
           exit 0\n\
         fi\n\
         exit 1\n",
        out_marker.display()
    );
    fs::write(&script_path, script).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let dropin = json!({
        "harnesses": [{
            "id": "mock-pty-cli",
            "name": "Mock PTY CLI",
            "tier": "community",
            "protocol": "openai",
            "footprint": "tiny",
            "fit": "mock pty test",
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
                "rules": true,
                "skills": false,
                "mcp": false,
                "custom_agents": false,
                "weak_tool_call_fallback": false
            }
        }]
    });
    fs::write(
        dir.join("harnesses.d").join("mock.json"),
        serde_json::to_vec_pretty(&dropin).unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("config.json"),
        b"{\"gateway\":{\"host\":\"127.0.0.1\",\"port\":18765},\"models\":{\"qwen4\":{}}}\n",
    )
    .unwrap();

    store_vault_entry_with_provider(
        &dir,
        "MOCK_INSTALL_TOKEN",
        "tok_ultra_secret_987654",
        &LocalOnlyKeyring,
    )
    .unwrap();

    let mgr = InstallSessionManager::new();
    let started = mgr
        .start_session(
            &dir,
            StartSessionOpts {
                harness_id: "mock-pty-cli".to_string(),
                install_prereqs: false,
                auto_answer_routine: true,
                accept_license: false,
            },
        )
        .expect("start_session must succeed");

    // Wait for RoutineSafe PATH prompt to be auto-answered and SecretToken prompt to appear.
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut saw_token_prompt = false;
    while Instant::now() < deadline {
        let snap = mgr.status(&started.session_id, 0).unwrap();
        if matches!(snap.prompt_state, InstallerPromptState::SecretToken { .. }) {
            saw_token_prompt = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    assert!(saw_token_prompt, "expected SecretToken prompt state");

    // Agent attempts raw secret text -> rejected!
    let raw_attempt = mgr.send_input(
        &dir,
        &started.session_id,
        SendInputReq {
            source: InputSource::Agent,
            text: Some("tok_ultra_secret_987654".to_string()),
            secret_ref: None,
            ephemeral_secret: false,
        },
    );
    assert!(
        raw_attempt.is_err(),
        "Agent raw input on SecretToken prompt must be rejected"
    );

    // Agent injects blind secret_ref -> succeeds!
    mgr.send_input(
        &dir,
        &started.session_id,
        SendInputReq {
            source: InputSource::Agent,
            text: None,
            secret_ref: Some("MOCK_INSTALL_TOKEN".to_string()),
            ephemeral_secret: false,
        },
    )
    .expect("blind secret_ref injection must succeed");

    // Wait for session completion and auto-wiring.
    let mut final_snap = None;
    while Instant::now() < deadline {
        let snap = mgr.status(&started.session_id, 0).unwrap();
        if snap.status == SessionStatus::Succeeded || snap.status == SessionStatus::Failed {
            final_snap = Some(snap);
            break;
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    let snap = final_snap.expect("PTY session did not finish before timeout");
    assert_eq!(snap.status, SessionStatus::Succeeded, "snap: {snap:?}");
    assert_eq!(snap.exit_code, Some(0));
    assert!(out_marker.is_file(), "mock installer marker missing");
    assert!(
        cfg_target.is_file(),
        "auto-wired env_profile config missing"
    );

    let transcript: String = snap.chunks.iter().map(|c| c.text.as_str()).collect();
    assert!(
        !transcript.contains("tok_ultra_secret_987654"),
        "secret leaked into PTY transcript: {transcript}"
    );
    assert!(
        transcript.contains("[REDACTED:SECRET]"),
        "expected redaction marker in transcript: {transcript}"
    );

    let _ = fs::remove_dir_all(&dir);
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

    // Agent MUST be hard-blocked from answering sudo prompts.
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

    // Direct HumanUi ephemeral input succeeds without persisting to secrets_store or transcript.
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
