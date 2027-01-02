// crates/locaility-cli/tests/parts/cli_ratchet_pick.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `cargo xtask check-file-size` ratchet-baseline and `llm-use pick --json` /
//! MCP `locaility_pick` parity integration tests.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

use super::{bin_path, run_git_isolated, run_xtask_cmd};
use crate::common::TempDir;

#[test]
fn check_file_size_enforces_limit_and_ratchet_baseline() {
    let run_fs = |cwd: &Path, args: &[&str]| {
        let mut full = vec!["check-file-size"];
        full.extend_from_slice(args);
        run_xtask_cmd(cwd, &full)
    };

    let tmp = TempDir::new("file-size-ratchet");
    let git = |args: &[&str]| {
        let _ = run_git_isolated(&tmp.path, args);
    };

    git(&["init"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test User"]);
    fs::create_dir_all(tmp.path.join("src")).unwrap();
    fs::write(
        tmp.path.join("src/ok.rs"),
        "// src/ok.rs\n".to_string() + &"fn a() {}\n".repeat(4),
    )
    .unwrap();
    fs::write(
        tmp.path.join("src/big.rs"),
        "// src/big.rs\n".to_string() + &"fn b() {}\n".repeat(11),
    )
    .unwrap();
    git(&["add", "."]);

    let fail = run_fs(&tmp.path, &["--limit", "10"]);
    assert_eq!(fail.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&fail.stdout).contains("src/big.rs"));

    let bl = tmp.path.join(".file-size-baseline");
    fs::write(&bl, "# ratchet baseline\n12 src/big.rs\n").unwrap();
    let pass = run_fs(
        &tmp.path,
        &["--limit", "10", "--baseline", bl.to_str().unwrap()],
    );
    assert!(
        pass.status.success(),
        "expected pass: {}{}",
        String::from_utf8_lossy(&pass.stdout),
        String::from_utf8_lossy(&pass.stderr)
    );

    fs::write(
        tmp.path.join("src/big.rs"),
        "// src/big.rs\n".to_string() + &"fn b() {}\n".repeat(12),
    )
    .unwrap();
    let grow = run_fs(
        &tmp.path,
        &["--limit", "10", "--baseline", bl.to_str().unwrap()],
    );
    assert_eq!(grow.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&grow.stdout).contains("exceeds baseline max 12"));

    fs::write(
        tmp.path.join("src/big.rs"),
        "// src/big.rs\n".to_string() + &"fn b() {}\n".repeat(7),
    )
    .unwrap();
    let strict = run_fs(
        &tmp.path,
        &[
            "--limit",
            "10",
            "--baseline",
            bl.to_str().unwrap(),
            "--strict-baseline",
        ],
    );
    assert_eq!(strict.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&strict.stdout).contains("remove from baseline"));
}

#[test]
fn cli_use_pick_json_and_mcp_pick_parity() {
    let tmp = TempDir::new("pick-parity");
    let cfg = json!({
        "runtime": "static",
        "gateway": {"host": "127.0.0.1", "port": 1},
        "nodes": {
            "worker-a": {"url": "http://127.0.0.1:2", "tags": ["fast"], "enabled": true}
        },
        "slots": [
            {"name": "slot1", "node": "local", "memory_gib": 20.0, "max_concurrency": 1},
            {"name": "slot2", "node": "worker-a", "memory_gib": 12.0, "max_concurrency": 2}
        ],
        "models": {
            "fast-7b": {"memory_gib": 6.0, "tier": "small", "tags": ["triage"], "pin": "tag:fast"},
            "big-32b": {"memory_gib": 18.0, "tier": "large", "tags": ["code"], "pin": "node:local"}
        }
    });
    fs::write(
        tmp.path.join("config.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();

    let cli = Command::new(bin_path())
        .args(["use", "pick", "triage", "--json"])
        .env("LOCAILITY_STATE", &tmp.path)
        .env("LOCAILITY_TEST_PROCESSES", "[]")
        .output()
        .expect("run use pick --json");
    assert!(
        cli.status.success(),
        "cli pick failed: {}",
        String::from_utf8_lossy(&cli.stderr)
    );
    let cli_json: Value = serde_json::from_slice(&cli.stdout).expect("parse cli pick json");
    assert_eq!(cli_json["model"], "fast-7b");
    assert_eq!(cli_json["node"], "worker-a");
    assert_eq!(cli_json["slot"], "slot2");
    assert_eq!(cli_json["in_flight"], 0);
    assert_eq!(cli_json["max_concurrency"], 2);
    assert_eq!(cli_json["busy"], false);
    assert_eq!(cli_json["parallel_ready"], true);

    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"0"}}});
    let call = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"locaility_pick","arguments":{"task":"triage"}}});
    let mut child = Command::new(bin_path())
        .arg("mcp")
        .env("LOCAILITY_STATE", &tmp.path)
        .env("LOCAILITY_TEST_PROCESSES", "[]")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp");
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{init}").unwrap();
        writeln!(stdin, "{call}").unwrap();
    }
    let out = child.wait_with_output().expect("wait mcp");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let call_line = stdout
        .lines()
        .find(|l| l.contains("\"id\":2"))
        .expect("mcp response line");
    let mcp_resp: Value = serde_json::from_str(call_line).unwrap();
    let mcp_json: Value =
        serde_json::from_str(mcp_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(cli_json, mcp_json);
}

#[test]
#[cfg(unix)]
fn cross_tier_hook_runners_execute_drain_local_and_pre_push_fallback_under_foreign_git_dir() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new("cross-tier-hooks");
    let state = tmp.path.join("state");
    fs::create_dir_all(&state).unwrap();

    // 1. `locaility hook drain-local` exercises the OnceLock drain callback registered by main().
    let drain_out = Command::new(bin_path())
        .args(["kit", "hook", "drain-local", "--state-dir"])
        .arg(&state)
        .stdin(Stdio::null())
        .output()
        .expect("run drain-local");
    assert!(drain_out.status.success());
    let drain_json: Value =
        serde_json::from_str(&String::from_utf8_lossy(&drain_out.stdout)).unwrap();
    assert_eq!(drain_json["status"], json!("ok"));

    // 2. `locaility hook pre-push-verify` without a prior receipt exercises the registered
    // fallback CLI runner (`llm-use run`) even when a foreign GIT_DIR is set in env.
    let repo = tmp.path.join("dirty-pkg");
    fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .expect("git");
        assert!(out.status.success());
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.email", "t@example.com"]);
    git(&["config", "user.name", "Test"]);
    fs::write(repo.join("package.json"), "{\"name\":\"t\"}\n").unwrap();
    fs::write(repo.join("index.js"), "export const v = 1;\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "init"]);
    fs::write(repo.join("index.js"), "export const v = 2;\n").unwrap();

    let fake_bin = tmp.path.join("fakebin");
    fs::create_dir_all(&fake_bin).unwrap();
    let marker = tmp.path.join("fallback-runner-ran.txt");
    let fake_npm = fake_bin.join("npm");
    fs::write(
        &fake_npm,
        format!(
            "#!/bin/sh\necho \"$@\" > \"{}\"\nexit 0\n",
            marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&fake_npm, fs::Permissions::from_mode(0o755)).unwrap();

    let path_env = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let verify_out = Command::new(bin_path())
        .args(["kit", "hook", "pre-push-verify", "--state-dir"])
        .arg(&state)
        .arg("--project")
        .arg(&repo)
        .env("PATH", path_env)
        .env("GIT_DIR", tmp.path.join("foreign-nonexistent-git-dir"))
        .env_remove("LOCAILITY_BYPASS_HOOKS")
        .stdin(Stdio::null())
        .output()
        .expect("run pre-push-verify");
    assert!(
        verify_out.status.success(),
        "pre-push-verify failed: {}{}",
        String::from_utf8_lossy(&verify_out.stdout),
        String::from_utf8_lossy(&verify_out.stderr)
    );
    assert!(
        marker.is_file(),
        "registered cross-tier pre-push fallback runner did not execute fake npm test!"
    );
}
