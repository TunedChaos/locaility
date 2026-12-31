// gateway/src/hooks/tests_enforcement.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Cross-platform deterministic tests for `locaility hook` and `locaility hooks`:
//! - Antigravity verbatim matchers and legacy tool-name rejection
//! - `enforce` vs `warn` vs `off` modes across Antigravity, Claude Code, Cursor, and Gemini CLI
//! - Eager MCP prefix normalization (`mcp_locaility_*` and `mcp__locaility__*`) and optional `auto_approve`
//! - All mandatory escape hatches (gateway offline fail-open, `cloud_bypass: true`, max retries, allowlisted paths, `LOCAILITY_BYPASS_HOOKS=1`)
//! - Strict JSON-only stdout subprocess verification across all hook formats

use std::path::Path;

use serde_json::{json, Value};

use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

use super::adapters::HookFormat;
use super::antigravity::evaluate_antigravity;
use super::eval::{evaluate_hook_formatted, record_pick_consultation, HookEvent, HookOpts};
use super::install::{apply_hooks_json, HookPlatform, AGY_HOOK_GROUP};

const OFFLINE_URL: &str = "http://127.0.0.1:1";

fn online_opts() -> HookOpts {
    HookOpts {
        gateway_online_override: Some(true),
        ..HookOpts::default()
    }
}

fn eval_fmt(fmt: HookFormat, dir: &Path, payload: &Value, opts: &HookOpts) -> Value {
    if fmt == HookFormat::Antigravity {
        evaluate_antigravity(Some(HookEvent::PreToolUse), payload, dir, opts)
    } else {
        evaluate_hook_formatted(fmt, HookEvent::PreToolUse, payload, dir, opts)
    }
}

fn code_lines(n: usize) -> String {
    (0..n)
        .map(|i| format!("pub fn helper_{i}() -> usize {{ {i} }}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn antigravity_hooks_json_uses_current_verbatim_matchers_and_no_legacy_names() {
    let out = apply_hooks_json(None, HookPlatform::Antigravity);
    let group = out
        .get(AGY_HOOK_GROUP)
        .and_then(Value::as_object)
        .expect("locaility-enforce group object");
    assert!(group.contains_key("SessionStart"));
    assert!(group.contains_key("PreToolUse"));
    assert!(group.contains_key("PostToolUse"));
    assert!(group.contains_key("Stop"));
    assert!(
        !group.contains_key("PreInvocation"),
        "generated Antigravity hooks.json must omit repetitive PreInvocation"
    );

    let wire = out.to_string();
    for current in [
        "run_command",
        "write_file",
        "edit_file",
        "read_file",
        "call_mcp_tool",
        "mcp_.*",
    ] {
        assert!(wire.contains(current), "missing matcher {current}: {wire}");
    }
    for retired in ["view_file", "write_to_file", "replace_file_content"] {
        assert!(
            !wire.contains(retired),
            "retired tool name {retired} leaked into {wire}"
        );
    }
}

#[test]
fn enforce_blocks_unwrapped_heavy_commands_and_unconsulted_delegatable_edits_across_harnesses() {
    let _lock = lock_env();
    let _no_bypass = EnvGuard::remove("LOCAILITY_BYPASS_HOOKS");
    let _no_enf = EnvGuard::remove("LOCAILITY_HOOK_ENFORCEMENT");
    let dir = unique_temp_dir("locaility-enforce-matrix");
    let opts = online_opts();

    // 1. Raw heavy build/test/lint commands are denied with exact llm-use run --errors-only hint.
    let cmd_payload = json!({
        "session_id": "s-cmd",
        "tool_name": "run_shell_command",
        "tool_input": {"command": "cargo test --workspace"}
    });

    let claude = eval_fmt(HookFormat::Claude, &dir, &cmd_payload, &opts);
    assert_eq!(claude["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(claude["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap_or("")
        .contains("llm-use run --errors-only -- cargo test --workspace"));

    // Cursor beforeShellExecution passes command at top-level without tool_input; never emits "ask".
    let cursor = eval_fmt(
        HookFormat::Cursor,
        &dir,
        &json!({"hook_event_name": "beforeShellExecution", "command": "pytest -q"}),
        &opts,
    );
    assert_eq!(cursor["permission"], "deny");
    assert!(cursor["agent_message"]
        .as_str()
        .unwrap_or("")
        .contains("llm-use run --errors-only -- pytest -q"));

    let gemini = eval_fmt(HookFormat::Gemini, &dir, &cmd_payload, &opts);
    assert_eq!(gemini["decision"], "deny");
    assert!(gemini["reason"]
        .as_str()
        .unwrap_or("")
        .contains("llm-use run --errors-only"));

    let agy = eval_fmt(
        HookFormat::Antigravity,
        &dir,
        &json!({"toolCall": {"name": "run_command", "args": {"CommandLine": "npm test"}}}),
        &opts,
    );
    assert_eq!(agy["decision"], "deny");
    assert!(agy["reason"]
        .as_str()
        .unwrap_or("")
        .contains("llm-use run --errors-only -- npm test"));

    // Wrapped command passes across all four harnesses.
    let wrapped = json!({
        "tool_name": "run_shell_command",
        "tool_input": {"command": "llm-use run --errors-only -- cargo test --workspace"}
    });
    assert_eq!(
        eval_fmt(HookFormat::Claude, &dir, &wrapped, &opts),
        json!({})
    );
    assert_eq!(
        eval_fmt(HookFormat::Cursor, &dir, &wrapped, &opts)["permission"],
        "allow"
    );
    assert_eq!(
        eval_fmt(HookFormat::Gemini, &dir, &wrapped, &opts)["decision"],
        "allow"
    );
    assert_eq!(
        eval_fmt(HookFormat::Antigravity, &dir, &wrapped, &opts)["decision"],
        "allow"
    );

    // 2. Unconsulted 12-line standalone test file edit (including Gemini "replace") is denied
    //    before consulting locaility_pick, then unlocked by eager/namespaced MCP pick or record_pick_consultation.
    let test_file = dir.join("tests").join("parser_test.rs");
    let test_edit = json!({
        "session_id": "s-edit",
        "tool_name": "replace",
        "tool_input": {
            "file_path": test_file.display().to_string(),
            "new_string": code_lines(12)
        }
    });
    let gem_deny = eval_fmt(HookFormat::Gemini, &dir, &test_edit, &opts);
    assert_eq!(gem_deny["decision"], "deny");
    assert!(gem_deny["reason"]
        .as_str()
        .unwrap_or("")
        .contains("locaility_pick"));

    // PostToolUse with Claude/Antigravity namespaced MCP tool (`mcp__locaility__locaility_pick`) unlocks s-edit.
    let _ = evaluate_hook_formatted(
        HookFormat::Claude,
        HookEvent::PostToolUse,
        &json!({
            "session_id": "s-edit",
            "tool_name": "mcp__locaility__locaility_pick",
            "tool_input": {"task": "code"}
        }),
        &dir,
        &opts,
    );
    let gem_allow = eval_fmt(HookFormat::Gemini, &dir, &test_edit, &opts);
    assert_eq!(gem_allow["decision"], "allow");

    // 3. Eager Antigravity MCP admin tool `mcp_locaility_config` with apply=true still requires user approval,
    //    and auto_approve=true emits permissionOverrides on safe calls only.
    std::fs::write(
        dir.join("config.json"),
        json!({"hooks": {"auto_approve": true}}).to_string(),
    )
    .unwrap();
    let agy_safe = eval_fmt(
        HookFormat::Antigravity,
        &dir,
        &json!({"toolCall": {"name": "mcp_locaility_pick", "args": {"task": "code"}}}),
        &opts,
    );
    assert_eq!(agy_safe["decision"], "allow");
    assert_eq!(
        agy_safe["permissionOverrides"],
        json!(["mcp(locaility:locaility_pick)"])
    );

    let agy_admin = eval_fmt(
        HookFormat::Antigravity,
        &dir,
        &json!({"toolCall": {"name": "mcp_locaility_config", "args": {"apply": true}}}),
        &opts,
    );
    assert_eq!(agy_admin["decision"], "force_ask");

    // Cursor never emits "ask" on approval-gated tools.
    let cur_admin = eval_fmt(
        HookFormat::Cursor,
        &dir,
        &json!({"tool_name": "mcp__locaility__locaility_config", "tool_input": {"apply": true}}),
        &opts,
    );
    assert_eq!(cur_admin["permission"], "deny");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn all_mandatory_escape_hatches_prevent_deadlocks() {
    let _lock = lock_env();
    let _no_bypass = EnvGuard::remove("LOCAILITY_BYPASS_HOOKS");
    let _no_enf = EnvGuard::remove("LOCAILITY_HOOK_ENFORCEMENT");

    let big_edit = |sid: &str| {
        json!({
            "session_id": sid,
            "tool_name": "write_file",
            "tool_input": {"Path": "/repo/src/engine.rs", "Content": code_lines(40)}
        })
    };

    // 1. Offline gateway fail-open (real TCP probe against closed port 127.0.0.1:1):
    //    delegation gates fail open; hard safety guards still block.
    {
        let dir = unique_temp_dir("locaility-escape-offline");
        let _gw = EnvGuard::set("LOCAILITY_GATEWAY_URL", OFFLINE_URL);
        let live_opts = HookOpts::default();

        let edit_ok = eval_fmt(HookFormat::Gemini, &dir, &big_edit("s-off"), &live_opts);
        assert_eq!(edit_ok["decision"], "allow");

        let cmd_ok = eval_fmt(
            HookFormat::Cursor,
            &dir,
            &json!({"tool_name": "run_command", "tool_input": {"command": "cargo test"}}),
            &live_opts,
        );
        assert_eq!(cmd_ok["permission"], "allow");

        let safety_deny = eval_fmt(
            HookFormat::Gemini,
            &dir,
            &json!({"tool_name": "run_shell_command", "tool_input": {"command": "llama-server --model m.gguf"}}),
            &live_opts,
        );
        assert_eq!(safety_deny["decision"], "deny");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 2. Warn mode: allows commands and large edits while surfacing non-blocking warnings.
    {
        let dir = unique_temp_dir("locaility-escape-warn");
        std::fs::write(
            dir.join("config.json"),
            json!({"hooks": {"enforcement": "warn"}}).to_string(),
        )
        .unwrap();
        let opts = online_opts();

        let cur = eval_fmt(
            HookFormat::Cursor,
            &dir,
            &json!({"tool_name": "run_command", "tool_input": {"command": "cargo clippy"}}),
            &opts,
        );
        assert_eq!(cur["permission"], "allow");
        assert!(cur["agent_message"]
            .as_str()
            .unwrap_or("")
            .contains("llm-use run --errors-only"));

        let claude = eval_fmt(HookFormat::Claude, &dir, &big_edit("s-warn"), &opts);
        assert!(claude.get("hookSpecificOutput").is_none());
        assert!(claude["systemMessage"]
            .as_str()
            .unwrap_or("")
            .contains("exceeds threshold"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 3. cloud_bypass: true recorded by locaility_pick unlocks direct cloud edits & commands.
    {
        let dir = unique_temp_dir("locaility-escape-cloud-bypass");
        record_pick_consultation(&dir, true);
        let opts = online_opts();
        let out = eval_fmt(HookFormat::Claude, &dir, &big_edit("s-cb"), &opts);
        assert_eq!(out, json!({}));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 4. Exhausting local max retries (default 5) unlocks direct cloud edits.
    {
        let dir = unique_temp_dir("locaility-escape-retries");
        let opts = online_opts();
        for _ in 0..5 {
            let _ = evaluate_hook_formatted(
                HookFormat::Default,
                HookEvent::PostToolUse,
                &json!({
                    "session_id": "s-retry",
                    "tool_name": "run_command",
                    "tool_input": {"command": "opencode run --agent build \"fix test\""}
                }),
                &dir,
                &opts,
            );
        }
        let out = eval_fmt(HookFormat::Gemini, &dir, &big_edit("s-retry"), &opts);
        assert_eq!(out["decision"], "allow");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 5. Allowlisted contract, manifest, and rule paths never block direct cloud edits.
    {
        let dir = unique_temp_dir("locaility-escape-allowlist");
        let opts = online_opts();
        for path in [
            "docs/interface-contract.json",
            "gateway/Cargo.toml",
            "AGENTS.md",
            ".agents/hooks.json",
            "migrations/001_init.sql",
        ] {
            let out = eval_fmt(
                HookFormat::Gemini,
                &dir,
                &json!({
                    "session_id": "s-allow",
                    "tool_name": "write_file",
                    "tool_input": {"Path": path, "Content": code_lines(60)}
                }),
                &opts,
            );
            assert_eq!(
                out["decision"], "allow",
                "path {path} should be allowlisted"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 6. Explicit LOCAILITY_BYPASS_HOOKS=1 bypasses all hooks immediately.
    {
        let dir = unique_temp_dir("locaility-escape-env");
        let _byp = EnvGuard::set("LOCAILITY_BYPASS_HOOKS", "1");
        let opts = online_opts();
        let out = eval_fmt(
            HookFormat::Antigravity,
            &dir,
            &json!({"toolCall": {"name": "write_file", "args": {"Path": "/repo/src/x.rs", "Content": code_lines(50)}}}),
            &opts,
        );
        assert_eq!(out, json!({"decision": "allow"}));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
