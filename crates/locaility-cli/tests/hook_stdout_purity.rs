// crates/locaility-cli/tests/hook_stdout_purity.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Black-box integration test spawning the compiled `locaility-gateway` binary
//! across every hook format (`antigravity`, `claude`, `cursor`, `gemini`, `default`)
//! to verify exit code `0` and strict JSON-only stdout (zero non-JSON bytes on stdout,
//! including when offline fail-open or warn-mode diagnostics log to stderr).

mod common;

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use common::TempDir;
use serde_json::{json, Value};

#[test]
fn strict_json_only_stdout_subprocess_across_all_formats_and_modes() {
    let tmp = TempDir::new("hook-stdout-purity");
    let bin = env!("CARGO_BIN_EXE_locaility-gateway");

    // Seed warn mode on a second state dir to verify warn diagnostics go strictly to stderr.
    let warn_dir = tmp.path.join("warn-state");
    fs::create_dir_all(&warn_dir).unwrap();
    fs::write(
        warn_dir.join("config.json"),
        json!({"hooks": {"enforcement": "warn"}}).to_string(),
    )
    .unwrap();

    for state in [&tmp.path, &warn_dir] {
        for fmt in ["antigravity", "claude", "cursor", "gemini", "default"] {
            for cmd in ["cargo test", "llama-server --model x.gguf"] {
                let payload = json!({
                    "hookEventName": "PreToolUse",
                    "session_id": format!("sub-{fmt}"),
                    "tool_name": "run_shell_command",
                    "tool_input": {"command": cmd},
                    "toolCall": {"name": "run_command", "args": {"CommandLine": cmd}}
                });
                let mut child = Command::new(bin)
                    .args([
                        "kit",
                        "hook",
                        "pre-tool-use",
                        "--state-dir",
                        state.to_str().unwrap(),
                        "--format",
                        fmt,
                    ])
                    .env("LOCAILITY_GATEWAY_URL", "http://127.0.0.1:1")
                    .env_remove("LOCAILITY_BYPASS_HOOKS")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("spawn locaility hook");
                {
                    let stdin = child.stdin.as_mut().expect("stdin");
                    stdin
                        .write_all(payload.to_string().as_bytes())
                        .expect("write payload");
                }
                let out = child.wait_with_output().expect("wait hook");
                assert_eq!(
                    out.status.code(),
                    Some(0),
                    "hook format={fmt} cmd={cmd} exited non-zero: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                let raw_stdout = String::from_utf8_lossy(&out.stdout);
                let trimmed = raw_stdout.trim();
                assert!(
                    trimmed.starts_with('{') && trimmed.ends_with('}') && !trimmed.contains('\n'),
                    "non-JSON or multi-line stdout pollution for format={fmt}: {raw_stdout:?}"
                );
                let parsed: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
                    panic!("invalid JSON stdout for format={fmt} ({e}): {raw_stdout}")
                });
                assert!(parsed.is_object());
            }
        }
    }
}
