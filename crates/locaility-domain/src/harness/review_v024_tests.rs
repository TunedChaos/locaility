// crates/locaility-domain/src/harness/review_v024_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Whole-branch code-review regression tests (v0.24.0) covering multi-line
//! secret rejection, `hf_` token redaction, `!ECHO` localized password fail-closed
//! agent blocking, 3-chunk split secret holdback without dropping trailing prompts,
//! `SessionStart` dismissal filtering, shell `--install` `PreToolUse` approval,
//! and `"default_model": "auto"` model resolution in `upgrade_advisor`.

use std::collections::BTreeMap;
use std::fs;

use serde_json::json;

use super::auto_select::AutoHarnessIntent;
use super::intel_sync::{
    write_verified_harness_intel, HarnessIntelBundle, HarnessUpgradeNotice, UPSTREAM_HARNESS_ATTR,
};
use super::load_harnesses;
use super::pty_prompts::{classify_installer_prompt, InstallerPromptState};
use super::pty_session::scrub_chunk_stream_for_test;
use super::upgrade_advisor::{
    dismiss_harness_recommendation, evaluate_uninstalled_upgrade_with_detected,
};
use crate::config::Config;
use crate::hooks::guards::{needs_user_approval, safe_locaility_auto_approve};
use crate::hooks::harness_match::build_session_start_radar_notice;
use crate::kit::test_env::unique_temp_dir;
use crate::secrets_store::{store_vault_entry_with_provider, KeyringProvider};
use crate::selector::{SlotSnapshot, Tier};

struct NoKeyring;
impl KeyringProvider for NoKeyring {
    fn tool_name(&self) -> Option<&str> {
        None
    }
    fn is_available(&self) -> bool {
        false
    }
    fn store(&self, _: &str, _: &str) -> Result<(), String> {
        Err("off".into())
    }
    fn lookup(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn delete(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
}

#[test]
fn review_rejects_multiline_secret_values_and_redacts_hf_tokens() {
    let dir = unique_temp_dir("locaility-rev-multiline");
    let err =
        store_vault_entry_with_provider(&dir, "HF_TOKEN", "first_line\ninjected_cmd", &NoKeyring);
    assert!(
        err.is_err(),
        "internal newline in secret value must be rejected"
    );

    let fake_hf = format!("Invalid token: hf_{}", "a".repeat(28));
    let mut val = json!({"msg": fake_hf});
    let count = crate::secrets::scan_and_apply(&mut val, "redact").unwrap();
    assert_eq!(count, 1, "expected hf_ token to be redacted: {val}");
    assert!(!val.to_string().contains("hf_aaaaaa"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn review_echo_off_blocks_unclassified_or_localized_password_prompts() {
    // German sudo prompt with ECHO disabled on PTY slave must classify as EphemeralSudo, not None!
    let st = classify_installer_prompt("Passwort fuer benutzer: ", true);
    assert!(
        matches!(
            st,
            InstallerPromptState::EphemeralSudo {
                agent_input_allowed: false,
                ..
            }
        ),
        "expected EphemeralSudo when echo_disabled=true on non-token prompt, got {st:?}"
    );

    #[cfg(unix)]
    {
        use super::pty_prompts::InputSource;
        use super::pty_session::{InstallSessionManager, SendInputReq, StartSessionOpts};
        use std::time::{Duration, Instant};

        let dir = unique_temp_dir("locaility-rev-echo-off");
        fs::create_dir_all(dir.join("harnesses.d")).unwrap();
        let script_path = dir.join("de-sudo.sh");
        fs::write(
            &script_path,
            "#!/bin/sh\nstty -echo 2>/dev/null || true\nprintf 'Passwort: '\nread pw\nstty echo 2>/dev/null || true\nexit 0\n",
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(
            dir.join("harnesses.d").join("de.json"),
            serde_json::to_vec_pretty(&json!({
                "harnesses": [{
                    "id": "de-sudo-cli",
                    "tier": "community",
                    "footprint": "tiny",
                    "fit": "test",
                    "binaries": ["sh"],
                    "config_path": dir.join("de.env").to_str().unwrap(),
                    "install_cmd": script_path.to_str().unwrap(),
                    "run_template": "sh -c {prompt}",
                    "wire_strategy": "env_profile",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": false, "skills": false, "mcp": false, "custom_agents": false, "weak_tool_call_fallback": false}
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(dir.join("config.json"), b"{}\n").unwrap();

        let mgr = InstallSessionManager::new();
        let snap = mgr
            .start_session(
                &dir,
                StartSessionOpts {
                    harness_id: "de-sudo-cli".to_string(),
                    install_prereqs: false,
                    auto_answer_routine: false,
                    accept_license: false,
                },
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            let cur = mgr.status(&snap.session_id, 0).unwrap();
            if !cur.chunks.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let blocked = mgr.send_input(
            &dir,
            &snap.session_id,
            SendInputReq {
                source: InputSource::Agent,
                text: Some("sneaky".to_string()),
                secret_ref: None,
                ephemeral_secret: false,
            },
        );
        assert!(
            blocked.is_err(),
            "Agent input while PTY has !ECHO must fail closed"
        );
        let _ = mgr.cancel(&snap.session_id);
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn review_cross_chunk_3way_split_secret_never_leaks_prefix_and_preserves_trailing_prompt() {
    let secrets = vec!["tok_split_secret_123456".to_string()];
    let (emitted_after_1, emitted_all) = scrub_chunk_stream_for_test(
        &secrets,
        &[
            "ECHO=tok_split",
            "_secret_",
            "123456\nOverwrite config? [y/N] ",
        ],
    );
    assert!(
        !emitted_after_1.contains("tok_split"),
        "poller after chunk 1 must not see partial secret prefix: {emitted_after_1}"
    );
    assert!(
        !emitted_all.contains("tok_split_secret_123456"),
        "full stream leaked secret: {emitted_all}"
    );
    assert!(
        emitted_all.contains("[REDACTED:SECRET]"),
        "missing redaction marker: {emitted_all}"
    );
    assert!(
        emitted_all.contains("Overwrite config? [y/N]"),
        "trailing prompt was dropped after cross-chunk redaction: {emitted_all}"
    );
}

#[test]
fn review_session_start_suppresses_dismissed_radar_upgrades() {
    let dir = unique_temp_dir("locaility-rev-radar-dismiss");
    fs::write(
        dir.join("config.json"),
        b"{\"harness\":{\"id\":\"auto\"}}\n",
    )
    .unwrap();
    write_verified_harness_intel(
        &dir,
        &HarnessIntelBundle {
            schema_version: 1,
            fetched_at_epoch: 1_780_000_000,
            attribution: UPSTREAM_HARNESS_ATTR.to_string(),
            top_uninstalled_upgrade: Some(HarnessUpgradeNotice {
                id: "uninstalled-xyz-cli".to_string(),
                name: "Uninstalled XYZ".to_string(),
                score: 95.0,
                fit: "sandbox CLI".to_string(),
                preview_cmd: "locaility harness select uninstalled-xyz-cli --dry-run".to_string(),
            }),
            ..HarnessIntelBundle::default()
        },
    )
    .unwrap();

    let before = build_session_start_radar_notice(&dir).unwrap_or_default();
    assert!(before.contains("uninstalled-xyz-cli"));

    dismiss_harness_recommendation(&dir, Some("uninstalled-xyz-cli"), false).unwrap();
    let after = build_session_start_radar_notice(&dir).unwrap_or_default();
    assert!(
        !after.contains("uninstalled-xyz-cli"),
        "SessionStart radar kept nagging after dismissal: {after}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn review_shell_harness_install_requires_pre_tool_use_approval_and_blocks_auto_approve() {
    let shell_install = json!({"command": "locaility harness select aider --install"});
    assert!(
        needs_user_approval("Bash", &shell_install, &json!({})).is_some(),
        "shell locaility harness --install must require user approval"
    );
    assert!(
        safe_locaility_auto_approve("Bash", &shell_install, &json!({})).is_none(),
        "shell locaility harness --install must never auto-approve"
    );

    let secret_mut = json!({"command": "locaility secret set HF_TOKEN --stdin"});
    assert!(
        safe_locaility_auto_approve("Bash", &secret_mut, &json!({})).is_none(),
        "mutating locaility secret set must not auto-approve"
    );

    let interactive_tui = json!({"command": "locaility tui"});
    assert!(
        safe_locaility_auto_approve("Bash", &interactive_tui, &json!({})).is_none(),
        "interactive locaility tui without --once must not auto-approve in headless agent shells"
    );

    let once_tui = json!({"command": "locaility tui --once"});
    assert!(
        safe_locaility_auto_approve("Bash", &once_tui, &json!({})).is_some(),
        "read-only locaility tui --once should remain eligible for auto-approve"
    );
}

#[test]
fn review_default_model_auto_resolves_underlying_7b_model_for_upgrade_advisor() {
    let dir = unique_temp_dir("locaility-rev-auto-model");
    let cfg_val = json!({
        "default_model": "auto",
        "gateway": {"host": "127.0.0.1", "port": 18765},
        "models": {"qwen2.5-coder-7b": {"params_b": 7.0, "memory_gib": 5.2}},
        "slots": [{"name": "gpu0", "device": "gpu", "memory_gib": 8.0}]
    });
    fs::write(
        dir.join("config.json"),
        serde_json::to_vec_pretty(&cfg_val).unwrap(),
    )
    .unwrap();
    let mut remote_scores = BTreeMap::new();
    remote_scores.insert("aider".to_string(), 92.0);
    write_verified_harness_intel(
        &dir,
        &HarnessIntelBundle {
            schema_version: 1,
            fetched_at_epoch: 1_780_000_000,
            remote_scores,
            ..HarnessIntelBundle::default()
        },
    )
    .unwrap();

    let all = load_harnesses(&dir).unwrap();
    let opencode = all.iter().find(|e| e.id == "opencode").unwrap().clone();
    let parsed_cfg = Config::from_value(&cfg_val).unwrap();
    let slots = vec![SlotSnapshot {
        name: "gpu0".to_string(),
        memory_gib: 8.0,
        model: Some("qwen2.5-coder-7b".to_string()),
        ready: true,
        device: "gpu".to_string(),
        ..SlotSnapshot::default()
    }];
    let installed = vec!["opencode".to_string()];

    // Passing Some("auto") (from default_model="auto") must resolve qwen2.5-coder-7b (7B),
    // detecting the edit_diff capability gap instead of assuming a synthetic 14B model!
    let prompt = evaluate_uninstalled_upgrade_with_detected(
        &dir,
        &cfg_val,
        &parsed_cfg,
        &slots,
        &[opencode],
        Some("auto"),
        AutoHarnessIntent::General,
        Tier::Medium,
        None,
        Some(&installed),
    )
    .expect("expected 7B edit_diff upgrade prompt even when default_model is 'auto'");
    assert!(matches!(prompt.id.as_str(), "aider" | "cecli" | "oh-my-pi"));

    let _ = fs::remove_dir_all(&dir);
}
