// crates/locaility-domain/src/hooks/eval_post.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `PostToolUse` session tracking and `Stop` idle-model shutdown reminder hooks.

use std::path::Path;

use serde_json::{json, Value};

use super::{tool_input_from, tool_name_from, HookEvent};
use crate::hooks::guards;
use crate::hooks::state::{load_store, now_unix, save_store, session_id_from};
use crate::hooks::subagent;

pub fn eval_post_tool_use(payload: &Value, state_dir: &Path) -> Value {
    let raw_tool = tool_name_from(payload);
    let raw_input = tool_input_from(payload);
    let (tool, input) = guards::unwrap_mcp_call(raw_tool, raw_input);
    let sid = session_id_from(payload);
    let mut store = load_store(state_dir);
    let mut claim_store_changed = false;
    let is_sub_payload = subagent::payload_marks_subagent(payload);
    let fresh_steps = if matches!(
        tool,
        "locaility_pick" | "locaility_plan" | "locaility_profile"
    ) && !is_sub_payload
        && store.last_global_pick_claimed_by.is_none()
    {
        store.last_global_pick_claimed_by = Some(sid.clone());
        claim_store_changed = true;
        store.last_global_planned_steps.clone()
    } else {
        Vec::new()
    };
    let entry = store.sessions.entry(sid.clone()).or_default();
    let mut changed = claim_store_changed;
    if !fresh_steps.is_empty() {
        entry.planned_steps = fresh_steps;
        entry.spawned_subagent_seq = 0;
        changed = true;
    }
    if is_sub_payload && !entry.is_subagent {
        entry.is_subagent = true;
        changed = true;
    }

    if payload.get("cloud_bypass").and_then(Value::as_bool) == Some(true)
        || input.get("cloud_bypass").and_then(Value::as_bool) == Some(true)
    {
        entry.cloud_bypass = true;
        entry.pick_consulted = true;
        changed = true;
    }

    if let Some(cmd) = guards::extract_shell_command_any(tool, input, payload) {
        let lower = cmd.to_ascii_lowercase();
        let tokens: Vec<&str> = cmd.split_whitespace().collect();
        if lower.contains("llm-use pick")
            || lower.contains("llm-use plan-task")
            || lower.contains("locaility review-packet")
        {
            entry.pick_consulted = true;
            entry.spawned_subagent_seq = 0;
            changed = true;
        }
        if lower.contains("llm-use run") {
            entry.local_run_ran = true;
            changed = true;
        }
        if lower.contains("llm-ask skip") {
            entry.pick_consulted = true;
            entry.local_pass_ran = true;
            entry.local_pass_kind = Some("llm-ask-skip".to_string());
            changed = true;
        } else if lower.contains("llm-ask ") || lower.starts_with("llm-ask") {
            entry.pick_consulted = true;
            entry.local_pass_ran = true;
            entry.local_pass_kind = Some("llm-ask".to_string());
            if let Some(pos) = tokens.iter().position(|t| t.ends_with("llm-ask")) {
                if let Some(model) = tokens
                    .get(pos + 1)
                    .copied()
                    .filter(|m| !m.starts_with('-') && *m != "usage" && *m != "skip")
                {
                    entry.active_model = Some(model.to_string());
                }
            }
            changed = true;
        }
        if let Some(hid) = crate::hooks::harness_match::match_harness_pass_cmd(cmd, state_dir) {
            entry.pick_consulted = true;
            entry.local_pass_ran = true;
            entry.local_pass_kind = Some(format!("local-harness:{hid}"));
            entry.local_exec_attempts = entry.local_exec_attempts.saturating_add(1);
            changed = true;
        }
        if lower.contains("llm-use down") {
            entry.active_model = None;
            changed = true;
        } else if lower.contains("llm-use load") || lower.contains("llm-use up") {
            if let Some(pos) = tokens.iter().position(|t| *t == "load" || *t == "up") {
                if let Some(model) = tokens.get(pos + 1).filter(|m| !m.starts_with('-')) {
                    entry.active_model = Some((*model).to_string());
                    changed = true;
                }
            }
        }
    } else if matches!(
        tool,
        "locaility_pick" | "locaility_plan" | "locaility_profile"
    ) {
        entry.pick_consulted = true;
        changed = true;
    } else if matches!(tool, "locaility_ask" | "locaility_skip") {
        entry.pick_consulted = true;
        entry.local_pass_ran = true;
        entry.local_pass_kind = Some(tool.to_string());
        if let Some(model) = input.get("model").and_then(Value::as_str) {
            entry.active_model = Some(model.to_string());
        }
        changed = true;
    } else if tool == "locaility_run" {
        entry.local_run_ran = true;
        changed = true;
    } else if tool == "locaility_unload" {
        entry.active_model = None;
        changed = true;
    }

    if subagent::record_post_tool_subagent_def(tool, input, &mut entry.incapable_defined_subagents)
    {
        changed = true;
    }

    if crate::hooks::verify_gate::update_post_tool_verify_state(
        tool,
        input,
        payload,
        None,
        &mut entry.dirty_code_files,
        &mut entry.dirty_code_lines,
        &mut entry.reminded_major_change,
    ) {
        changed = true;
    }

    if changed {
        entry.updated_at = now_unix();
        let snapshot = entry.clone();
        save_store(state_dir, &mut store);
        return json!({
            "event": HookEvent::PostToolUse.as_str(),
            "decision": "allow",
            "continue": true,
            "session_id": sid,
            "session_state": snapshot,
        });
    }

    let snapshot = entry.clone();
    json!({
        "event": HookEvent::PostToolUse.as_str(),
        "decision": "allow",
        "continue": true,
        "session_id": sid,
        "session_state": snapshot,
    })
}
