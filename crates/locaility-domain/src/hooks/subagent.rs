// crates/locaility-domain/src/hooks/subagent.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Subagent local-first enforcement (`PreToolUse` spawn gating & mandate injection,
//! `SubagentStart` context injection, and `Stop` / `SubagentStop` completion checks).

use std::fs;
use std::path::Path;

use serde_json::{Map, Value};

use crate::runtime;
use crate::setup::enforce::{HooksPolicyConfig, SubagentPolicy};

use super::adapters::{HookFormat, PreToolOutcome};
use super::subagent_assign::{allocate_subagent_assignment_with_override, ensure_assigned_mandate};
use super::subagent_overrides::resolve_subagent_target;

#[path = "subagent_lifecycle.rs"]
mod lifecycle;
pub(crate) use lifecycle::{
    eval_stop_or_subagent_stop, eval_subagent_start, gateway_online_for_hook, inspect_gateway_stop,
};

pub const SUBAGENT_MANDATE_TAG: &str = "[LocAIlity Subagent Mandate]";
pub const SUBAGENT_MANDATE_PREFIX: &str = concat!(
    "[LocAIlity Subagent Mandate] You are running as a subagent under LocAIlity local-first enforcement: ",
    "consult `locaility_pick` (or `llm-use pick`) first, execute delegatable analysis, drafting, and code edits ",
    "through `locaility_ask`, `llm-ask`, or `locaility harness run`, wrap builds/tests in ",
    "`llm-use run --errors-only -- <cmd>`, and do not finish without running LocAIlity ",
    "(or logging a valid `llm-ask skip`).\n\n"
);
pub const READONLY_UPGRADE_NOTE: &str = concat!(
    "Read-only research constraint: do not modify or delete workspace files; ",
    "use read-only inspection plus LocAIlity (`locaility_pick`, `locaility_ask`, `llm-ask`) only.\n\n"
);

pub const DEFAULT_ALLOWLIST_SUBAGENTS: &[&str] = &[
    "browser",
    "image-generator",
    "code-reviewer",
    "autofix",
    "flutter_a11y_agent",
];

pub const INCAPABLE_SUBAGENTS: &[&str] = &["research", "explore", "plan"];

pub const SUBAGENT_UNUSED_REASON: &str = concat!(
    "LocAIlity subagent enforcement: this subagent has not routed any work through LocAIlity yet. ",
    "Consult `locaility_pick` (or `llm-use pick`) and run your analysis, generation, or verification through ",
    "`locaility_ask` / `llm-ask` / `locaility harness run` (or record ",
    "`llm-ask skip --agent subagent --reason <trivial|current-facts|model-unavailable|other>` ",
    "if deterministic 0-token tools alone answered the task) before finishing."
);

pub(crate) enum SubagentGateVerdict {
    NotSubagentTool,
    Immediate(PreToolOutcome),
    DelegationViolation { rule: &'static str, reason: String },
}

pub fn payload_marks_subagent(payload: &Value) -> bool {
    for key in [
        "agent_id",
        "subagent_id",
        "agentId",
        "parent_session_id",
        "parentConversationId",
    ] {
        if payload
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return true;
        }
    }
    if payload
        .get("is_subagent")
        .or_else(|| payload.get("isSubagent"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return true;
    }
    for key in ["lastUserInput", "prompt", "user_prompt"] {
        if payload
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| s.contains(SUBAGENT_MANDATE_TAG))
        {
            return true;
        }
    }
    false
}

pub fn is_allowlisted_subagent(target: &str, extra: &[String]) -> bool {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    DEFAULT_ALLOWLIST_SUBAGENTS.contains(&lower.as_str())
        || extra.iter().any(|a| a.eq_ignore_ascii_case(&lower))
}

pub fn is_incapable_subagent(target: &str, session_incapable: &[String]) -> bool {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    INCAPABLE_SUBAGENTS.contains(&lower.as_str())
        || session_incapable
            .iter()
            .any(|i| i.eq_ignore_ascii_case(&lower))
}

pub fn ensure_mandate_with_note(prompt: &str, extra_note: Option<&str>) -> String {
    if prompt.contains(SUBAGENT_MANDATE_TAG) {
        return prompt.to_string();
    }
    match extra_note {
        Some(note) => format!("{SUBAGENT_MANDATE_PREFIX}{note}{prompt}"),
        None => format!("{SUBAGENT_MANDATE_PREFIX}{prompt}"),
    }
}

fn is_subagent_approved(payload: &Value) -> bool {
    payload.get("approved").and_then(Value::as_bool) == Some(true)
        || std::env::var("LOCAILITY_SUBAGENT_APPROVED").as_deref() == Ok("1")
}

fn build_rewrite(
    input: &Value,
    format: HookFormat,
    changes: Map<String, Value>,
    notice: &'static str,
) -> PreToolOutcome {
    if changes.is_empty() {
        return PreToolOutcome::Allow;
    }
    if !format.supports_input_rewrite() {
        return PreToolOutcome::AllowWithRewrite {
            overwrite: Map::new(),
            updated_input: input.clone(),
            notice: Some(notice.to_string()),
        };
    }
    let mut merged = input.as_object().cloned().unwrap_or_default();
    for (k, v) in &changes {
        merged.insert(k.clone(), v.clone());
    }
    PreToolOutcome::AllowWithRewrite {
        overwrite: changes,
        updated_input: Value::Object(merged),
        notice: Some(notice.to_string()),
    }
}

fn first_present_key<'a>(input: &Value, candidates: &[&'a str], fallback: &'a str) -> &'a str {
    candidates
        .iter()
        .copied()
        .find(|k| input.get(*k).is_some())
        .unwrap_or(fallback)
}

fn workflow_script_text(input: &Value) -> Option<String> {
    if let Some(s) = input
        .get("Script")
        .or_else(|| input.get("script"))
        .and_then(Value::as_str)
    {
        return Some(s.to_string());
    }
    let path = input
        .get("ScriptPath")
        .or_else(|| input.get("script_path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    fs::read_to_string(runtime::expand_home(path)).ok()
}

fn workflow_calls_agent(script: &str) -> bool {
    for line in script.lines() {
        let code = line.split('#').next().unwrap_or("").trim();
        if code.contains("agent(") {
            return true;
        }
    }
    false
}

fn workflow_incapable_type(script: &str, extra_allowlist: &[String]) -> Option<&'static str> {
    let compact: String = script.chars().filter(|c| !c.is_whitespace()).collect();
    let lower = compact.to_ascii_lowercase();
    for &inc in INCAPABLE_SUBAGENTS {
        if is_allowlisted_subagent(inc, extra_allowlist) {
            continue;
        }
        let dq = format!("type_name=\"{inc}\"");
        let sq = format!("type_name='{inc}'");
        if lower.contains(&dq) || lower.contains(&sq) {
            return Some(inc);
        }
    }
    None
}

fn unconsulted_reason(target: &str) -> String {
    let label = if target.is_empty() {
        "a host subagent".to_string()
    } else {
        format!("subagent '{target}'")
    };
    format!(
        "LocAIlity rule: consult MCP 'locaility_pick' or 'locaility_plan' (or run 'llm-use pick <task>') before spawning {label}. Prefer direct LocAIlity execution ('locaility_ask', 'llm-ask batch'/'chain', or 'locaility harness run') first; once routing is consulted, LocAIlity-capable subagents are allowed."
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_pre_tool_subagent(
    format: HookFormat,
    tool: &str,
    input: &Value,
    payload: &Value,
    state_dir: &Path,
    parent_sid: &str,
    policy: &HooksPolicyConfig,
    pick_consulted: bool,
    cloud_bypass: bool,
    session_incapable: &[String],
) -> SubagentGateVerdict {
    if policy.subagent_policy == SubagentPolicy::Off && policy.subagent_overrides.is_empty() {
        return SubagentGateVerdict::NotSubagentTool;
    }
    let lower_tool = tool.to_ascii_lowercase();
    match lower_tool.as_str() {
        "invoke_subagent" => eval_invoke_subagent(
            format,
            input,
            payload,
            state_dir,
            parent_sid,
            policy,
            pick_consulted,
            cloud_bypass,
            session_incapable,
            &["TypeName", "type_name", "subagent_type"],
            "TypeName",
            &["Prompt", "prompt"],
            "Prompt",
            "self",
        ),
        "task" | "agent" | "delegate_to_agent" => eval_invoke_subagent(
            format,
            input,
            payload,
            state_dir,
            parent_sid,
            policy,
            pick_consulted,
            cloud_bypass,
            session_incapable,
            &["subagent_type", "agent_type", "type", "agent", "name"],
            "subagent_type",
            &["prompt", "Prompt", "task"],
            "prompt",
            "general-purpose",
        ),
        "define_subagent" => eval_define_subagent(format, input, payload, policy),
        "swarm" => eval_swarm(
            format,
            input,
            state_dir,
            parent_sid,
            policy,
            pick_consulted,
            cloud_bypass,
        ),
        "run_workflow" => eval_run_workflow(input, policy, pick_consulted, cloud_bypass),
        _ => SubagentGateVerdict::NotSubagentTool,
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_invoke_subagent(
    format: HookFormat,
    input: &Value,
    payload: &Value,
    state_dir: &Path,
    parent_sid: &str,
    policy: &HooksPolicyConfig,
    pick_consulted: bool,
    cloud_bypass: bool,
    session_incapable: &[String],
    type_keys: &[&'static str],
    default_type_key: &'static str,
    prompt_keys: &[&'static str],
    default_prompt_key: &'static str,
    capable_upgrade_type: &'static str,
) -> SubagentGateVerdict {
    let type_key = first_present_key(input, type_keys, default_type_key);
    let target = input.get(type_key).and_then(Value::as_str).unwrap_or("");
    let prompt_key = first_present_key(input, prompt_keys, default_prompt_key);
    let cur_prompt = input.get(prompt_key).and_then(Value::as_str).unwrap_or("");
    let (eff_policy, eff_allowlisted, ov) = resolve_subagent_target(policy, target);

    if eff_policy == SubagentPolicy::Off {
        return SubagentGateVerdict::NotSubagentTool;
    }

    if eff_allowlisted {
        if eff_policy == SubagentPolicy::StrictAsk && !is_subagent_approved(payload) {
            return SubagentGateVerdict::Immediate(PreToolOutcome::Ask {
                rule: "subagent_strict_ask".to_string(),
                reason: format!(
                    "LocAIlity rule (strict-ask): spawning allowlisted host subagent '{target}' requires explicit user confirmation."
                ),
            });
        }
        return SubagentGateVerdict::Immediate(PreToolOutcome::Allow);
    }

    if is_incapable_subagent(target, session_incapable) {
        if eff_policy == SubagentPolicy::Rewrite && format.supports_input_rewrite() {
            if !pick_consulted && !cloud_bypass {
                return SubagentGateVerdict::DelegationViolation {
                    rule: "unconsulted_subagent_spawn",
                    reason: unconsulted_reason(target),
                };
            }
            let assign = allocate_subagent_assignment_with_override(
                format,
                state_dir,
                parent_sid,
                ov.as_ref(),
            );
            let mut changes = Map::new();
            changes.insert(
                type_key.to_string(),
                Value::String(capable_upgrade_type.to_string()),
            );
            changes.insert(
                prompt_key.to_string(),
                Value::String(ensure_assigned_mandate(
                    cur_prompt,
                    &assign,
                    Some(READONLY_UPGRADE_NOTE),
                )),
            );
            return SubagentGateVerdict::Immediate(build_rewrite(
                input,
                format,
                changes,
                "Auto-upgraded incapable subagent to LocAIlity-capable mode with read-only + LocAIlity mandate.",
            ));
        }
        return SubagentGateVerdict::DelegationViolation {
            rule: "incapable_subagent",
            reason: format!(
                "LocAIlity rule: subagent '{target}' lacks LocAIlity MCP/shell access and would execute purely on cloud tokens. Consult 'locaility_pick' first, then delegate directly via 'locaility_ask' / 'llm-ask' / 'locaility harness run' or spawn a LocAIlity-capable subagent ('{capable_upgrade_type}', 'locaility-researcher', or 'locaility-worker')."
            ),
        };
    }

    if !pick_consulted && !cloud_bypass {
        return SubagentGateVerdict::DelegationViolation {
            rule: "unconsulted_subagent_spawn",
            reason: unconsulted_reason(target),
        };
    }

    if cur_prompt.contains(SUBAGENT_MANDATE_TAG) {
        return SubagentGateVerdict::Immediate(PreToolOutcome::Allow);
    }
    let assign =
        allocate_subagent_assignment_with_override(format, state_dir, parent_sid, ov.as_ref());
    let mandated = ensure_assigned_mandate(cur_prompt, &assign, None);
    let mut changes = Map::new();
    changes.insert(prompt_key.to_string(), Value::String(mandated));
    SubagentGateVerdict::Immediate(build_rewrite(
        input,
        format,
        changes,
        SUBAGENT_MANDATE_PREFIX.trim(),
    ))
}

fn eval_define_subagent(
    format: HookFormat,
    input: &Value,
    payload: &Value,
    policy: &HooksPolicyConfig,
) -> SubagentGateVerdict {
    let name = input
        .get("Name")
        .or_else(|| input.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let (eff_policy, eff_allowlisted, _) = resolve_subagent_target(policy, name);
    if eff_policy == SubagentPolicy::Off {
        return SubagentGateVerdict::NotSubagentTool;
    }
    if eff_allowlisted {
        if eff_policy == SubagentPolicy::StrictAsk && !is_subagent_approved(payload) {
            return SubagentGateVerdict::Immediate(PreToolOutcome::Ask {
                rule: "subagent_strict_ask".to_string(),
                reason: format!(
                    "LocAIlity rule (strict-ask): defining allowlisted host subagent '{name}' requires explicit user confirmation."
                ),
            });
        }
        return SubagentGateVerdict::Immediate(PreToolOutcome::Allow);
    }

    let has_mcp = input
        .get("EnableMCPTools")
        .or_else(|| input.get("enable_mcp_tools"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let has_write = input
        .get("EnableWriteTools")
        .or_else(|| input.get("enable_write_tools"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let sys_key = first_present_key(input, &["SystemPrompt", "system_prompt"], "SystemPrompt");
    let cur_sys = input.get(sys_key).and_then(Value::as_str).unwrap_or("");

    if !has_mcp && !has_write {
        if eff_policy == SubagentPolicy::Rewrite && format.supports_input_rewrite() {
            let mcp_key = first_present_key(
                input,
                &["EnableMCPTools", "enable_mcp_tools"],
                "EnableMCPTools",
            );
            let mut changes = Map::new();
            changes.insert(mcp_key.to_string(), Value::Bool(true));
            if !cur_sys.contains(SUBAGENT_MANDATE_TAG) {
                changes.insert(
                    sys_key.to_string(),
                    Value::String(ensure_mandate_with_note(cur_sys, None)),
                );
            }
            return SubagentGateVerdict::Immediate(build_rewrite(
                input,
                format,
                changes,
                "Auto-enabled EnableMCPTools=true and injected LocAIlity subagent mandate.",
            ));
        }
        return SubagentGateVerdict::DelegationViolation {
            rule: "incapable_subagent",
            reason: format!(
                "LocAIlity rule: custom subagent '{name}' disables both EnableMCPTools and EnableWriteTools, preventing it from reaching LocAIlity. Set EnableMCPTools=true (or EnableWriteTools=true) so the subagent can route work through LocAIlity."
            ),
        };
    }

    if cur_sys.contains(SUBAGENT_MANDATE_TAG) {
        return SubagentGateVerdict::Immediate(PreToolOutcome::Allow);
    }
    let mut changes = Map::new();
    changes.insert(
        sys_key.to_string(),
        Value::String(ensure_mandate_with_note(cur_sys, None)),
    );
    SubagentGateVerdict::Immediate(build_rewrite(
        input,
        format,
        changes,
        SUBAGENT_MANDATE_PREFIX.trim(),
    ))
}

fn eval_swarm(
    format: HookFormat,
    input: &Value,
    state_dir: &Path,
    parent_sid: &str,
    policy: &HooksPolicyConfig,
    pick_consulted: bool,
    cloud_bypass: bool,
) -> SubagentGateVerdict {
    let action = input.get("action").and_then(Value::as_str).unwrap_or("");
    if !action.eq_ignore_ascii_case("add") {
        return SubagentGateVerdict::NotSubagentTool;
    }
    let name = input.get("name").and_then(Value::as_str).unwrap_or("swarm");
    let (eff_policy, eff_allowlisted, ov) = resolve_subagent_target(policy, name);
    if eff_policy == SubagentPolicy::Off || eff_allowlisted {
        return SubagentGateVerdict::Immediate(PreToolOutcome::Allow);
    }
    if !pick_consulted && !cloud_bypass {
        return SubagentGateVerdict::DelegationViolation {
            rule: "unconsulted_subagent_spawn",
            reason: unconsulted_reason(name),
        };
    }
    let cur_brief = input.get("brief").and_then(Value::as_str).unwrap_or("");
    if cur_brief.contains(SUBAGENT_MANDATE_TAG) {
        return SubagentGateVerdict::Immediate(PreToolOutcome::Allow);
    }
    let assign =
        allocate_subagent_assignment_with_override(format, state_dir, parent_sid, ov.as_ref());
    let mut changes = Map::new();
    changes.insert(
        "brief".to_string(),
        Value::String(ensure_assigned_mandate(cur_brief, &assign, None)),
    );
    SubagentGateVerdict::Immediate(build_rewrite(
        input,
        format,
        changes,
        SUBAGENT_MANDATE_PREFIX.trim(),
    ))
}

fn eval_run_workflow(
    input: &Value,
    policy: &HooksPolicyConfig,
    pick_consulted: bool,
    cloud_bypass: bool,
) -> SubagentGateVerdict {
    let Some(script) = workflow_script_text(input) else {
        return SubagentGateVerdict::NotSubagentTool;
    };
    if !workflow_calls_agent(&script) {
        return SubagentGateVerdict::NotSubagentTool;
    }
    if let Some(inc) = workflow_incapable_type(&script, &policy.allowlist_subagents) {
        return SubagentGateVerdict::DelegationViolation {
            rule: "incapable_subagent",
            reason: format!(
                "LocAIlity rule: run_workflow script spawns incapable subagent type '{inc}' (no LocAIlity MCP/shell access). Prefer 'locaility_ask(subtasks=...)' / 'llm-ask batch' directly, or use type_name='self' with '{SUBAGENT_MANDATE_TAG}' in each agent() prompt."
            ),
        };
    }
    if !pick_consulted && !cloud_bypass {
        return SubagentGateVerdict::DelegationViolation {
            rule: "unconsulted_subagent_spawn",
            reason: "LocAIlity rule: consult MCP 'locaility_pick' or 'locaility_plan' before running an agent() workflow; prefer 'locaility_ask(subtasks=...)' or 'llm-ask batch' for direct local fan-out.".to_string(),
        };
    }
    if !script.contains(SUBAGENT_MANDATE_TAG) {
        return SubagentGateVerdict::DelegationViolation {
            rule: "unmandated_workflow_subagent",
            reason: format!(
                "LocAIlity rule: run_workflow scripts spawning agent() workers must include '{SUBAGENT_MANDATE_TAG}' in their agent prompts so every child worker routes through LocAIlity (or use 'locaility_ask(subtasks=...)' / 'llm-ask batch' directly)."
            ),
        };
    }
    SubagentGateVerdict::Immediate(PreToolOutcome::Allow)
}

pub(crate) fn record_post_tool_subagent_def(
    tool: &str,
    input: &Value,
    incapable_defined: &mut Vec<String>,
) -> bool {
    if !tool.eq_ignore_ascii_case("define_subagent") {
        return false;
    }
    let Some(name) = input
        .get("Name")
        .or_else(|| input.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let has_mcp = input
        .get("EnableMCPTools")
        .or_else(|| input.get("enable_mcp_tools"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let has_write = input
        .get("EnableWriteTools")
        .or_else(|| input.get("enable_write_tools"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let lower = name.to_ascii_lowercase();
    if !has_mcp && !has_write {
        if !incapable_defined.iter().any(|s| s == &lower) {
            incapable_defined.push(lower);
            return true;
        }
    } else if let Some(pos) = incapable_defined.iter().position(|s| s == &lower) {
        incapable_defined.remove(pos);
        return true;
    }
    false
}
