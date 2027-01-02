// crates/locaility-domain/src/hooks/subagent_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and cross-platform enforcement tests for subagent local-first policy
//! (`preferences.subagent_policy`, spawn gating, mandate injection, session
//! isolation, cumulative direct-edit threshold, and subagent `Stop`/`SubagentStop`).

use std::path::Path;

use serde_json::json;

use super::adapters::HookFormat;
use super::antigravity::evaluate_antigravity;
use super::eval::{evaluate_hook_formatted, record_pick_consultation, HookEvent, HookOpts};
use super::subagent::SUBAGENT_MANDATE_TAG;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

fn online_opts() -> HookOpts {
    HookOpts {
        max_direct_edit_lines: None,
        gateway_online_override: Some(true),
    }
}

fn offline_opts() -> HookOpts {
    HookOpts {
        max_direct_edit_lines: None,
        gateway_online_override: Some(false),
    }
}

fn record_parent_pick(dir: &Path, sid: &str, fmt: HookFormat) {
    let payload = if fmt == HookFormat::Antigravity {
        let art = dir.join("art-parent");
        std::fs::create_dir_all(&art).unwrap();
        let out = evaluate_antigravity(
            Some(HookEvent::PostToolUse),
            &json!({
                "conversationId": sid,
                "artifactDirectoryPath": art.display().to_string(),
                "toolCall": {"name": "mcp_locaility_pick", "args": {"task": "code"}}
            }),
            dir,
            &online_opts(),
        );
        let _ = out;
        return;
    } else {
        json!({
            "session_id": sid,
            "tool_name": "mcp__locaility__locaility_pick",
            "tool_input": {"task": "code"}
        })
    };
    let _ = evaluate_hook_formatted(fmt, HookEvent::PostToolUse, &payload, dir, &online_opts());
}

#[test]
fn deny_incapable_blocks_research_and_explore_allows_ui_and_injects_mandate_after_pick() {
    let _lock = lock_env();
    let _b = EnvGuard::remove("LOCAILITY_BYPASS_HOOKS");
    let _e = EnvGuard::remove("LOCAILITY_HOOK_ENFORCEMENT");
    let _p = EnvGuard::remove("LOCAILITY_SUBAGENT_POLICY");

    let dir = unique_temp_dir("locaility-subagent-deny");
    let art = dir.join("art-parent");
    std::fs::create_dir_all(&art).unwrap();

    // 1. Allowlisted host-UI subagent (`browser`) is allowed immediately without parent pick.
    let browser_ok = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p1",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {"TypeName": "browser", "Role": "UI Audit", "Prompt": "Open localhost:18765"}
            }
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(browser_ok, json!({"decision": "allow"}));

    // 2. Incapable `research` subagent is denied even after parent consults pick.
    let research_deny = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p1",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {"TypeName": "research", "Role": "Explorer", "Prompt": "Scan repo"}
            }
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(research_deny["decision"], "deny");
    assert!(research_deny["reason"]
        .as_str()
        .unwrap_or("")
        .contains("lacks LocAIlity MCP/shell access"));

    // 3. Capable `self` subagent is denied before parent calls locaility_pick.
    let self_before_pick = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p1",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {"TypeName": "self", "Role": "Worker", "Prompt": "Draft parser"}
            }
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(self_before_pick["decision"], "deny");
    assert!(self_before_pick["reason"]
        .as_str()
        .unwrap_or("")
        .contains("locaility_pick"));

    // 4. After parent calls locaility_pick, `self` is allowed AND overwrite injects mandate idempotently.
    record_parent_pick(&dir, "p1", HookFormat::Antigravity);
    let self_after_pick = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p1",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {"TypeName": "self", "Role": "Worker", "Prompt": "Draft parser"}
            }
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(self_after_pick["decision"], "allow");
    let rewritten = self_after_pick["overwrite"]["Prompt"]
        .as_str()
        .expect("overwrite Prompt");
    assert!(rewritten.contains(SUBAGENT_MANDATE_TAG));
    assert!(rewritten.ends_with("Draft parser"));

    // Idempotent when mandate tag is already present (no double rewrite).
    let already_mandated = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p1",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {"TypeName": "self", "Role": "Worker", "Prompt": rewritten}
            }
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(already_mandated, json!({"decision": "allow"}));

    // 5. Claude `Explore` is denied; general `Task` gets updatedInput after parent pick.
    let claude_explore = evaluate_hook_formatted(
        HookFormat::Claude,
        HookEvent::PreToolUse,
        &json!({
            "session_id": "c-parent",
            "tool_name": "Task",
            "tool_input": {"subagent_type": "Explore", "prompt": "Search files"}
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(
        claude_explore["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );

    record_parent_pick(&dir, "c-parent", HookFormat::Claude);
    let claude_task = evaluate_hook_formatted(
        HookFormat::Claude,
        HookEvent::PreToolUse,
        &json!({
            "session_id": "c-parent",
            "tool_name": "Task",
            "tool_input": {"subagent_type": "general-purpose", "prompt": "Refactor module"}
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(
        claude_task["hookSpecificOutput"]["permissionDecision"],
        "allow"
    );
    assert!(claude_task["hookSpecificOutput"]["updatedInput"]["prompt"]
        .as_str()
        .unwrap_or("")
        .contains(SUBAGENT_MANDATE_TAG));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rewrite_strict_ask_off_and_custom_allowlist_policies_work_across_formats() {
    let _lock = lock_env();
    let _b = EnvGuard::remove("LOCAILITY_BYPASS_HOOKS");
    let _e = EnvGuard::remove("LOCAILITY_HOOK_ENFORCEMENT");
    let _p = EnvGuard::remove("LOCAILITY_SUBAGENT_POLICY");
    let _a = EnvGuard::remove("LOCAILITY_SUBAGENT_APPROVED");

    let dir = unique_temp_dir("locaility-subagent-modes");
    let art = dir.join("art-parent");
    std::fs::create_dir_all(&art).unwrap();

    // 1. `rewrite` upgrades Antigravity `research` -> `self` and tool-stripped `define_subagent` -> EnableMCPTools=true,
    //    while falling back to `deny` on formats without input rewrite (Gemini/Cursor).
    std::fs::write(
        dir.join("config.json"),
        json!({
            "preferences": {"subagent_policy": "rewrite"},
            "hooks": {"allowlist_subagents": ["custom-figma-agent"]}
        })
        .to_string(),
    )
    .unwrap();
    record_parent_pick(&dir, "p-rw", HookFormat::Antigravity);

    let custom_ui = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "unconsulted-parent",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {"name": "invoke_subagent", "args": {"TypeName": "custom-figma-agent", "Prompt": "Sync"}}
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(custom_ui, json!({"decision": "allow"}));

    let ag_rewritten = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p-rw",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {"name": "invoke_subagent", "args": {"TypeName": "research", "Prompt": "Inspect hooks"}}
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(ag_rewritten["decision"], "allow");
    assert_eq!(ag_rewritten["overwrite"]["TypeName"], "self");
    assert!(ag_rewritten["overwrite"]["Prompt"]
        .as_str()
        .unwrap_or("")
        .contains("Read-only research constraint"));

    let def_rewritten = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p-rw",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {
                "name": "define_subagent",
                "args": {"Name": "helper", "Description": "Helper", "SystemPrompt": "Help out"}
            }
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(def_rewritten["decision"], "allow");
    assert_eq!(def_rewritten["overwrite"]["EnableMCPTools"], true);
    assert!(def_rewritten["overwrite"]["SystemPrompt"]
        .as_str()
        .unwrap_or("")
        .contains(SUBAGENT_MANDATE_TAG));

    // Gemini lacks input rewrite -> falls back to deny on `research`.
    let gem_fallback = evaluate_hook_formatted(
        HookFormat::Gemini,
        HookEvent::PreToolUse,
        &json!({
            "session_id": "g-rw",
            "tool_name": "invoke_subagent",
            "tool_input": {"type_name": "research", "prompt": "Scan"}
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(gem_fallback["decision"], "deny");

    // 2. `strict-ask` prompts even on `browser`.
    std::fs::write(
        dir.join("config.json"),
        json!({"preferences": {"subagent_policy": "strict-ask"}}).to_string(),
    )
    .unwrap();
    let strict_browser = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p-strict",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {"name": "invoke_subagent", "args": {"TypeName": "browser", "Prompt": "Open page"}}
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(strict_browser["decision"], "force_ask");

    // 3. `off` bypasses subagent spawn checks entirely.
    std::fs::write(
        dir.join("config.json"),
        json!({"preferences": {"subagent_policy": "off"}}).to_string(),
    )
    .unwrap();
    let off_research = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p-off",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {"name": "invoke_subagent", "args": {"TypeName": "research", "Prompt": "Scan"}}
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(off_research, json!({"decision": "allow"}));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn swarm_and_run_workflow_enforce_parent_pick_capable_types_and_mandate_marker() {
    let _lock = lock_env();
    let _b = EnvGuard::remove("LOCAILITY_BYPASS_HOOKS");
    let _e = EnvGuard::remove("LOCAILITY_HOOK_ENFORCEMENT");
    let _p = EnvGuard::remove("LOCAILITY_SUBAGENT_POLICY");

    let dir = unique_temp_dir("locaility-subagent-workflow");
    let art = dir.join("art-wf");
    std::fs::create_dir_all(&art).unwrap();

    // Management swarm action (`status`) passes without parent pick.
    let swarm_status = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p-wf",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {"name": "swarm", "args": {"action": "status"}}
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(swarm_status, json!({"decision": "allow"}));

    // Pure `call_tool` workflow without `agent(` passes without parent pick.
    let tool_wf = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p-wf",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {"name": "run_workflow", "args": {"Script": "res = await call_tool('read_file', Path='/a')\nprint(res)"}}
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(tool_wf, json!({"decision": "allow"}));

    record_parent_pick(&dir, "p-wf", HookFormat::Antigravity);

    // `swarm` `add` gets mandate prepended to `brief`.
    let swarm_add = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p-wf",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {"name": "swarm", "args": {"action": "add", "name": "auditor", "brief": "Audit crate"}}
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(swarm_add["decision"], "allow");
    assert!(swarm_add["overwrite"]["brief"]
        .as_str()
        .unwrap_or("")
        .contains(SUBAGENT_MANDATE_TAG));

    // `run_workflow` with `type_name='research'` is denied.
    let wf_incapable = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p-wf",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {
                "name": "run_workflow",
                "args": {"Script": "await agent('[LocAIlity Subagent Mandate] check', {'type':'string'}, type_name='research')"}
            }
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(wf_incapable["decision"], "deny");

    // `run_workflow` missing `[LocAIlity Subagent Mandate]` is denied, then allowed once included.
    let wf_unmandated = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p-wf",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {
                "name": "run_workflow",
                "args": {"Script": "await agent('Audit module', {'type':'string'})"}
            }
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(wf_unmandated["decision"], "deny");

    let wf_ok = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p-wf",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {
                "name": "run_workflow",
                "args": {"Script": "await agent('[LocAIlity Subagent Mandate] Audit module via locaility_ask', {'type':'string'})"}
            }
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(wf_ok, json!({"decision": "allow"}));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parent_pick_never_leaks_to_subagents_cumulative_edits_gate_and_stop_blocks_once() {
    let _lock = lock_env();
    let _b = EnvGuard::remove("LOCAILITY_BYPASS_HOOKS");
    let _e = EnvGuard::remove("LOCAILITY_HOOK_ENFORCEMENT");
    let _p = EnvGuard::remove("LOCAILITY_SUBAGENT_POLICY");

    let dir = unique_temp_dir("locaility-subagent-isolation");
    let sub_art = dir.join("art-sub");
    std::fs::create_dir_all(&sub_art).unwrap();

    // Parent records MCP pick with cloud_bypass=true and claims it.
    record_pick_consultation(&dir, true);
    let parent_edit = evaluate_hook_formatted(
        HookFormat::Claude,
        HookEvent::PreToolUse,
        &json!({
            "session_id": "parent-sess",
            "tool_name": "Write",
            "tool_input": {"file_path": "/repo/src/lib.rs", "content": "fn a() {}\n".repeat(40)}
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(parent_edit, json!({}));

    // 1. Subagent (`SubagentStart` with `agent_id`) does NOT inherit parent's pick or cloud_bypass.
    let start_out = evaluate_hook_formatted(
        HookFormat::Claude,
        HookEvent::SubagentStart,
        &json!({"session_id": "parent-sess", "agent_id": "sub-42", "agent_type": "general-purpose"}),
        &dir,
        &online_opts(),
    );
    assert!(start_out["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or("")
        .contains(SUBAGENT_MANDATE_TAG));

    let test_path = dir.join("tests").join("sub_unit_test.rs");
    let sub_unconsulted = evaluate_hook_formatted(
        HookFormat::Claude,
        HookEvent::PreToolUse,
        &json!({
            "session_id": "parent-sess",
            "agent_id": "sub-42",
            "tool_name": "Write",
            "tool_input": {
                "file_path": test_path.display().to_string(),
                "content": "fn t() {}\n".repeat(10)
            }
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(
        sub_unconsulted["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );

    // 2. Cumulative code-edit threshold: first 15-line edit to existing file passes after pick,
    //    second 15-line edit (30 > 25 cumulative) blocks until a local pass runs!
    let _ = evaluate_hook_formatted(
        HookFormat::Claude,
        HookEvent::PostToolUse,
        &json!({
            "session_id": "parent-sess",
            "agent_id": "sub-42",
            "tool_name": "mcp__locaility__locaility_pick",
            "tool_input": {"task": "code"}
        }),
        &dir,
        &online_opts(),
    );
    let edit_15 = |file: &str| {
        json!({
            "session_id": "parent-sess",
            "agent_id": "sub-42",
            "tool_name": "Edit",
            "tool_input": {"file_path": file, "new_string": "let x = 1;\n".repeat(15)}
        })
    };
    assert_eq!(
        evaluate_hook_formatted(
            HookFormat::Claude,
            HookEvent::PreToolUse,
            &edit_15("/repo/src/mod_a.rs"),
            &dir,
            &online_opts()
        ),
        json!({})
    );
    let _ = evaluate_hook_formatted(
        HookFormat::Claude,
        HookEvent::PostToolUse,
        &edit_15("/repo/src/mod_a.rs"),
        &dir,
        &online_opts(),
    );
    let second_15 = evaluate_hook_formatted(
        HookFormat::Claude,
        HookEvent::PreToolUse,
        &edit_15("/repo/src/mod_b.rs"),
        &dir,
        &online_opts(),
    );
    assert_eq!(
        second_15["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );
    assert!(second_15["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap_or("")
        .contains("cumulative"));

    // 3. SubagentStop blocks once when subagent never ran LocAIlity, then allows on retry (no infinite loop),
    //    and fails open when gateway is offline.
    let stop1 = evaluate_hook_formatted(
        HookFormat::Claude,
        HookEvent::SubagentStop,
        &json!({"session_id": "parent-sess", "agent_id": "sub-42"}),
        &dir,
        &online_opts(),
    );
    assert_eq!(stop1["decision"], "block");
    assert!(stop1["reason"]
        .as_str()
        .unwrap_or("")
        .contains("not routed any work through LocAIlity"));

    let stop2 = evaluate_hook_formatted(
        HookFormat::Claude,
        HookEvent::SubagentStop,
        &json!({"session_id": "parent-sess", "agent_id": "sub-42"}),
        &dir,
        &online_opts(),
    );
    assert_eq!(stop2, json!({}));

    // Antigravity mandated subagent Stop blocks once with `decision: "continue"`, and fails open offline.
    let ag_stop_payload = json!({
        "conversationId": "ag-sub-1",
        "artifactDirectoryPath": sub_art.display().to_string(),
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "continuationActive": false,
        "lastUserInput": format!("{SUBAGENT_MANDATE_TAG} Summarize architecture")
    });
    assert_eq!(
        evaluate_antigravity(
            Some(HookEvent::Stop),
            &ag_stop_payload,
            &dir,
            &offline_opts()
        ),
        json!({})
    );
    let ag_block = evaluate_antigravity(
        Some(HookEvent::Stop),
        &ag_stop_payload,
        &dir,
        &online_opts(),
    );
    assert_eq!(ag_block["decision"], "continue");
    assert_eq!(
        evaluate_antigravity(
            Some(HookEvent::Stop),
            &ag_stop_payload,
            &dir,
            &online_opts()
        ),
        json!({})
    );

    // Subagent that ran `locaility_ask` stops cleanly on first try.
    let sub_art_ok = dir.join("art-sub-ok");
    std::fs::create_dir_all(&sub_art_ok).unwrap();
    let _ = evaluate_antigravity(
        Some(HookEvent::PostToolUse),
        &json!({
            "conversationId": "ag-sub-ok",
            "artifactDirectoryPath": sub_art_ok.display().to_string(),
            "lastUserInput": format!("{SUBAGENT_MANDATE_TAG} Summarize"),
            "toolCall": {"name": "mcp_locaility_ask", "args": {"model": "qwen3-4b", "prompt": "hi"}}
        }),
        &dir,
        &online_opts(),
    );
    let _ = evaluate_antigravity(
        Some(HookEvent::PostToolUse),
        &json!({
            "conversationId": "ag-sub-ok",
            "artifactDirectoryPath": sub_art_ok.display().to_string(),
            "toolCall": {"name": "mcp_locaility_unload", "args": {"down": true}}
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(
        evaluate_antigravity(
            Some(HookEvent::Stop),
            &json!({
                "conversationId": "ag-sub-ok",
                "artifactDirectoryPath": sub_art_ok.display().to_string(),
                "terminationReason": "NO_TOOL_CALL",
                "fullyIdle": true,
                "continuationActive": false,
                "lastUserInput": format!("{SUBAGENT_MANDATE_TAG} Summarize")
            }),
            &dir,
            &online_opts(),
        ),
        json!({})
    );

    let _ = std::fs::remove_dir_all(&dir);
}
