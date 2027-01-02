// crates/locaility-domain/src/harness/verify_install_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for weekly harness health/flag verification, sharding, and
//! isolated RAII sandbox PTY installation trials.

#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use serde_json::json;

use super::{extract_template_cli_flags, has_runtime_crash_signature, select_shard_indices};
#[cfg(unix)]
use super::{
    load_weekly_verify_report, run_weekly_ecosystem_pass, verify_harness_sandbox_install,
    verify_installed_harness,
};
#[cfg(unix)]
use crate::harness::HarnessEntry;
#[cfg(unix)]
use crate::kit::test_env::unique_temp_dir;

#[test]
fn detects_python_node_and_rust_crash_signatures_and_ignores_clean_help() {
    assert!(has_runtime_crash_signature("Usage: tool [OPTIONS]\n  --model MODEL\n").is_none());

    let py_tb = "Traceback (most recent call last):\n  File \"x.py\", line 1\nModuleNotFoundError: No module named 'pkg_resources'\n";
    let hit = has_runtime_crash_signature(py_tb).expect("must catch python traceback");
    assert!(hit.contains("Traceback") || hit.contains("ModuleNotFoundError"));

    let node_err = "Error [ERR_MODULE_NOT_FOUND]: Cannot find module '@foo/bar'";
    assert!(has_runtime_crash_signature(node_err).is_some());

    let rust_panic = "thread 'main' panicked at src/main.rs:12:5: boom";
    assert!(has_runtime_crash_signature(rust_panic).is_some());
}

#[test]
fn extracts_binary_subcommand_and_flags_skipping_env_assignments() {
    let (bin, sub, flags) = extract_template_cli_flags(
        "GOOSE_PROVIDER=locaility GOOSE_MODEL={model} goose run -t {prompt}",
    );
    assert_eq!(bin, "goose");
    assert_eq!(sub.as_deref(), Some("run"));
    assert_eq!(flags, vec!["-t".to_string()]);

    let (bin2, sub2, flags2) = extract_template_cli_flags(
        "codex exec -c model_provider=\"locaility\" --approve-for-me -m {model} {prompt}",
    );
    assert_eq!(bin2, "codex");
    assert_eq!(sub2.as_deref(), Some("exec"));
    assert_eq!(
        flags2,
        vec![
            "-c".to_string(),
            "--approve-for-me".to_string(),
            "-m".to_string()
        ]
    );
}

#[test]
fn shard_selector_partitions_all_indices_without_overlap_or_gaps() {
    let total = 44;
    let mut covered = Vec::new();
    for k in 1..=4 {
        let part = select_shard_indices(total, &format!("{k}/4")).expect("valid shard");
        assert!(!part.is_empty());
        covered.extend(part);
    }
    covered.sort_unstable();
    assert_eq!(covered, (0..44).collect::<Vec<_>>());
    assert!(select_shard_indices(total, "0/4").is_err());
    assert!(select_shard_indices(total, "5/4").is_err());
}

#[cfg(unix)]
#[test]
fn installed_health_check_catches_missing_cli_flags_and_passes_valid_wired_binary() {
    use std::os::unix::fs::PermissionsExt;

    let dir = unique_temp_dir("locaility-verify-installed");
    let bin_path = dir.join("mock-tool");
    fs::write(
        &bin_path,
        "#!/bin/sh\necho 'Usage: mock-tool --model <M> --prompt <P>'\nexit 0\n",
    )
    .unwrap();
    fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755)).unwrap();

    let cfg_file = dir.join("mock.env");
    fs::write(
        &cfg_file,
        "# Generated\nOPENAI_BASE_URL=\"http://127.0.0.1:18765/v1\"\n",
    )
    .unwrap();

    let good_entry: HarnessEntry = serde_json::from_value(json!({
        "id": "mock-good",
        "footprint": "test",
        "fit": "test",
        "binaries": ["mock-tool"],
        "extra_dirs": [],
        "prereqs": [],
        "config_path": cfg_file.display().to_string(),
        "install_cmd": "true",
        "run_template": "mock-tool --model {model} --prompt {prompt}",
        "wire_strategy": "env_profile",
        "capabilities": {
            "multi_model": true, "non_interactive": true, "read_only_agent": false,
            "rules": false, "skills": false, "mcp": false, "custom_agents": false,
            "weak_tool_call_fallback": false
        }
    }))
    .unwrap();

    let rec_good = verify_installed_harness(
        &good_entry,
        &bin_path,
        "http://127.0.0.1:18765/v1",
        &[],
        Duration::from_secs(5),
    );
    assert!(rec_good.passed(), "expected pass, got {rec_good:?}");

    let mut bad_flag_entry = good_entry.clone();
    bad_flag_entry.run_template = "mock-tool --nonexistent-flag {prompt}".to_string();
    let rec_bad = verify_installed_harness(
        &bad_flag_entry,
        &bin_path,
        "http://127.0.0.1:18765/v1",
        &[],
        Duration::from_secs(5),
    );
    assert!(!rec_bad.flags_ok);
    assert!(rec_bad
        .missing_flags
        .contains(&"--nonexistent-flag".to_string()));

    // Click default-group subcommands (`prompt*`) resolve subcommand flags across blank lines.
    let click_bin = dir.join("mock-click");
    fs::write(
        &click_bin,
        "#!/bin/sh\nif [ \"$1\" = \"prompt\" ]; then\n  echo 'Usage: mock-click prompt -m <M> [PROMPT]'\nelse\n  printf 'Usage: mock-click [OPTIONS] COMMAND\\n\\nCommands:\\n  prompt*  Execute a prompt\\n'\nfi\n",
    )
    .unwrap();
    fs::set_permissions(&click_bin, fs::Permissions::from_mode(0o755)).unwrap();
    let mut click_entry = good_entry;
    click_entry.binaries = vec!["mock-click".to_string()];
    click_entry.run_template = "mock-click -m {model} {prompt}".to_string();
    let rec_click = verify_installed_harness(
        &click_entry,
        &click_bin,
        "http://127.0.0.1:18765/v1",
        &[],
        Duration::from_secs(5),
    );
    assert!(
        rec_click.passed(),
        "expected click default-group pass: {rec_click:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn sandbox_install_verifier_installs_into_isolated_home_and_cleans_up_host() {
    let dir = unique_temp_dir("locaility-verify-sandbox");
    fs::create_dir_all(dir.join("harnesses.d")).unwrap();
    fs::write(
        dir.join("config.json"),
        b"{\"gateway\":{\"host\":\"127.0.0.1\",\"port\":18765},\"models\":{\"qwen4\":{}}}\n",
    )
    .unwrap();

    let dropin = json!({
        "harnesses": [{
            "id": "sbx-agent",
            "name": "Sandbox Agent",
            "tier": "community",
            "protocol": "openai",
            "footprint": "test",
            "fit": "test",
            "binaries": ["sbx-agent"],
            "extra_dirs": ["~/.local/bin"],
            "prereqs": [],
            "config_path": "~/.config/locaility/harnesses/sbx-agent.env",
            "install_cmd": "mkdir -p \"$HOME/.local/bin\" && printf '#!/bin/sh\\necho \"Usage: sbx-agent -m <M> -p <P>\"\\n' > \"$HOME/.local/bin/sbx-agent\" && chmod 755 \"$HOME/.local/bin/sbx-agent\"",
            "run_template": "sbx-agent -m {model} -p {prompt}",
            "wire_strategy": "env_profile",
            "capabilities": {
                "multi_model": true, "non_interactive": true, "read_only_agent": false,
                "rules": false, "skills": false, "mcp": false, "custom_agents": false,
                "weak_tool_call_fallback": false
            }
        }]
    });
    fs::write(
        dir.join("harnesses.d").join("sbx.json"),
        serde_json::to_vec_pretty(&dropin).unwrap(),
    )
    .unwrap();

    let catalog = crate::harness::load_catalog(&dir).unwrap();
    let entry = catalog
        .harnesses
        .into_iter()
        .find(|e| e.id == "sbx-agent")
        .unwrap();

    let rec = verify_harness_sandbox_install(&dir, &entry, Duration::from_secs(10));
    assert!(rec.passed(), "sandbox install trial must succeed: {rec:?}");
    assert_eq!(rec.pty_status.as_deref(), Some("succeeded"));

    // Weekly pass writes weekly_verify.json cleanly.
    let rep = run_weekly_ecosystem_pass(&dir).expect("weekly ecosystem pass");
    assert_eq!(rep.schema_version, 1);
    assert!(load_weekly_verify_report(&dir).is_some());

    let _ = fs::remove_dir_all(&dir);
}
