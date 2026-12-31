// gateway/src/hooks/eval.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Core evaluation logic and fail-safe policy engine for `locaility hook <event>`
//! across all supported agent harnesses (issue #63).
//!
//! All checks are deterministic and sub-millisecond on the fast path with zero
//! external runtime dependencies. Gateway probes use short synchronous loopback
//! TCP timeouts and fail open whenever the gateway is stopped or unreachable.

use std::path::Path;

use serde_json::{json, Value};

use crate::cli_kit::load_config_json;
use crate::cli_use::gateway_url;
use crate::config::Config;
use crate::selector;
use crate::setup::enforce::{resolve_hooks_policy, EnforcementLevel};
use crate::version;

use super::adapters::{encode_pre_tool, format_non_pre_tool, HookFormat, PreToolOutcome};
use super::guards;
use super::probe::{probe_gateway_reachable, probe_live_slots, sync_get_json};
pub use super::state::record_pick_consultation;
use super::state::{load_store, now_unix, save_store, session_id_from, GLOBAL_PICK_TTL_SECS};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    SessionStart,
    PreInvocation,
    PreToolUse,
    PostToolUse,
    Stop,
}

impl HookEvent {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "session-start" | "sessionstart" => Some(Self::SessionStart),
            "pre-invocation" | "preinvocation" | "user-prompt-submit" | "userpromptsubmit"
            | "beforesubmitprompt" => Some(Self::PreInvocation),
            "pre-tool-use"
            | "pretooluse"
            | "beforetool"
            | "beforeshellexecution"
            | "beforemcpexecution" => Some(Self::PreToolUse),
            "post-tool-use" | "posttooluse" | "aftertool" | "afterfileedit" => {
                Some(Self::PostToolUse)
            }
            "stop" => Some(Self::Stop),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionStart => "session-start",
            Self::PreInvocation => "pre-invocation",
            Self::PreToolUse => "pre-tool-use",
            Self::PostToolUse => "post-tool-use",
            Self::Stop => "stop",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct HookOpts {
    pub max_direct_edit_lines: Option<usize>,
    /// Optional deterministic test override for live gateway reachability.
    pub gateway_online_override: Option<bool>,
}

#[cfg(test)]
pub fn evaluate_hook(
    event: HookEvent,
    payload: &Value,
    state_dir: &Path,
    opts: &HookOpts,
) -> Value {
    evaluate_hook_formatted(HookFormat::Default, event, payload, state_dir, opts)
}

pub fn evaluate_hook_formatted(
    format: HookFormat,
    event: HookEvent,
    payload: &Value,
    state_dir: &Path,
    opts: &HookOpts,
) -> Value {
    let raw_cfg = load_config_json(state_dir);
    let policy = resolve_hooks_policy(&raw_cfg, opts.max_direct_edit_lines);
    if policy.enforcement == EnforcementLevel::Off {
        if event == HookEvent::PreToolUse {
            if format == HookFormat::Default {
                return json!({
                    "event": event.as_str(),
                    "decision": "allow",
                    "continue": true,
                    "disabled": true,
                });
            }
            return encode_pre_tool(format, &PreToolOutcome::Allow);
        }
        return format_non_pre_tool(
            format,
            event,
            json!({
                "event": event.as_str(),
                "decision": "allow",
                "continue": true,
                "disabled": true,
            }),
        );
    }
    match event {
        HookEvent::SessionStart => {
            format_non_pre_tool(format, event, eval_session_start(state_dir))
        }
        HookEvent::PreInvocation => {
            format_non_pre_tool(format, event, eval_pre_invocation(payload, state_dir))
        }
        HookEvent::PreToolUse => {
            let outcome = decide_pre_tool_outcome(payload, state_dir, &raw_cfg, opts, None, None);
            encode_pre_tool(format, &outcome)
        }
        HookEvent::PostToolUse => {
            let out = eval_post_tool_use(payload, state_dir);
            if format == HookFormat::Default {
                out
            } else {
                json!({})
            }
        }
        HookEvent::Stop => format_non_pre_tool(format, event, eval_stop(state_dir)),
    }
}

fn eval_session_start(state_dir: &Path) -> Value {
    let res = version::update_check(state_dir, None, false);
    let status = res
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("skipped");
    let message = res
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let update_available = status == "update-available";
    let mut out = json!({
        "event": HookEvent::SessionStart.as_str(),
        "decision": "allow",
        "continue": true,
        "status": status,
        "update_available": update_available,
        "update_check": res,
    });
    let mut ctx_parts = Vec::new();
    if update_available {
        ctx_parts.push(format!(
            "LocAIlity update available: {message}. Ask the user before running any update."
        ));
    }
    if let Some(radar) = super::harness_match::build_session_start_radar_notice(state_dir) {
        ctx_parts.push(radar);
    }
    out["harness_cmd_hint"] = json!(super::harness_match::session_harness_cmd_hint(state_dir));
    if !ctx_parts.is_empty() {
        out["additionalContext"] = json!(ctx_parts.join(" "));
    }
    out
}

fn extract_prompt(payload: &Value) -> &str {
    payload
        .get("prompt")
        .or_else(|| payload.get("user_prompt"))
        .or_else(|| payload.get("message"))
        .or_else(|| payload.pointer("/input/prompt"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn eval_pre_invocation(payload: &Value, state_dir: &Path) -> Value {
    let prompt = extract_prompt(payload);
    let (tier, _) = selector::task_target_tier(prompt);
    let tier_s = tier.as_str();
    let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
    let (gateway_online, slots) = probe_live_slots(&cfg);
    if cfg.models.is_empty() {
        let hint = format!(
            "LocAIlity routing hint: tier={tier_s}, no local models configured (gateway_online={gateway_online})."
        );
        return json!({
            "event": HookEvent::PreInvocation.as_str(),
            "decision": "allow",
            "continue": true,
            "tier": tier_s,
            "gateway_online": gateway_online,
            "additionalContext": hint,
        });
    }
    let req = selector::PickRequest {
        task: (!prompt.trim().is_empty()).then(|| prompt.to_string()),
        tier: None,
        allow_swap: false,
        require_downloaded: false,
        memory_budget_gib: None,
        ..selector::PickRequest::default()
    };
    let fleet = super::fleet::summarize_fleet(&cfg, &slots);
    let fleet_suffix = fleet.as_ref().map(|f| f.hint_suffix.as_str()).unwrap_or("");
    match selector::select_model(&cfg, &slots, &|_| true, &req) {
        Ok(mut pick) => {
            crate::harness::auto_select::attach_harness_to_pick(
                &mut pick,
                &cfg,
                &slots,
                state_dir,
                None,
                Some(prompt),
                Some(prompt),
                false,
            );
            let pick_tier_s = pick.tier.as_str();
            let slot_s = pick.slot.as_deref().unwrap_or("none");
            let node_s = pick.node.as_deref().unwrap_or("local");
            let h_suf = pick
                .harness
                .as_deref()
                .map(|h| format!(", harness={h}"))
                .unwrap_or_default();
            let hint = format!(
                "LocAIlity routing hint: tier={} pick={}{} (node={}, slot={}, busy={}, parallel_ready={}, gateway_online={}).{}",
                pick_tier_s, pick.model, h_suf, node_s, slot_s, pick.busy, pick.parallel_ready, gateway_online, fleet_suffix
            );
            let mut resp = json!({
                "event": HookEvent::PreInvocation.as_str(),
                "decision": "allow",
                "continue": true,
                "tier": tier_s,
                "gateway_online": gateway_online,
                "pick": {
                    "model": pick.model,
                    "tier": pick_tier_s,
                    "node": pick.node,
                    "slot": pick.slot,
                    "loaded_slot": pick.loaded_slot,
                    "would_swap": pick.would_swap,
                    "in_flight": pick.in_flight,
                    "max_concurrency": pick.max_concurrency,
                    "busy": pick.busy,
                    "parallel_ready": pick.parallel_ready,
                    "reason": pick.reason,
                    "harness": pick.harness,
                    "harness_mode": pick.harness_mode,
                    "harness_cmd_hint": pick.harness_cmd_hint,
                },
                "additionalContext": hint,
            });
            if let (Some(f), Some(obj)) = (fleet, resp.as_object_mut()) {
                obj.insert(
                    "fleet".to_string(),
                    serde_json::to_value(f).unwrap_or(Value::Null),
                );
            }
            resp
        }
        Err(reason) => {
            let hint = format!(
                "LocAIlity routing hint: tier={tier_s} (no local fit: {reason}; gateway_online={gateway_online}).{fleet_suffix}"
            );
            json!({
                "event": HookEvent::PreInvocation.as_str(),
                "decision": "allow",
                "continue": true,
                "tier": tier_s,
                "gateway_online": gateway_online,
                "additionalContext": hint,
            })
        }
    }
}

pub(crate) fn tool_name_from(payload: &Value) -> &str {
    payload
        .pointer("/toolCall/name")
        .or_else(|| payload.get("tool_name"))
        .or_else(|| payload.get("tool"))
        .or_else(|| payload.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

pub(crate) fn tool_input_from(payload: &Value) -> &Value {
    payload
        .pointer("/toolCall/args")
        .or_else(|| payload.get("tool_input"))
        .or_else(|| payload.get("input"))
        .or_else(|| payload.get("arguments"))
        .unwrap_or(&Value::Null)
}

/// Optional extra per-conversation state merged from Antigravity's scratch state.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ExtraSessionFlags {
    pub local_pass_ran: bool,
    pub pick_consulted: bool,
    pub cloud_bypass: bool,
    pub local_exec_attempts: u32,
    pub dirty_code_files: usize,
    pub dirty_code_lines: usize,
    pub reminded_major_change: bool,
}

/// Single source of truth for `PreToolUse` / `BeforeTool` enforcement and
/// fail-safe escape hatches across all supported harnesses.
pub(crate) fn decide_pre_tool_outcome(
    payload: &Value,
    state_dir: &Path,
    raw_cfg: &Value,
    opts: &HookOpts,
    artifact_dir: Option<&Path>,
    extra: Option<ExtraSessionFlags>,
) -> PreToolOutcome {
    let policy = resolve_hooks_policy(raw_cfg, opts.max_direct_edit_lines);
    if policy.enforcement == EnforcementLevel::Off {
        return PreToolOutcome::Allow;
    }

    let raw_tool = tool_name_from(payload);
    let raw_input = tool_input_from(payload);
    let (tool, input) = guards::unwrap_mcp_call(raw_tool, raw_input);
    let extra = extra.unwrap_or_default();
    let sid = session_id_from(payload);

    // 1. Hard safety and repo invariants (enforced even when gateway is offline).
    if let Some(cmd) = guards::extract_shell_command_any(tool, input, payload) {
        if guards::is_direct_model_server_cmd(cmd) {
            return PreToolOutcome::Deny {
                rule: "direct_model_server".to_string(),
                reason: "LocAIlity rule: do not launch model servers directly; load and unload models through 'llm-use load <model>' or the gateway.".to_string(),
            };
        }
        if guards::is_ci_polling_loop(cmd) {
            return PreToolOutcome::Deny {
                rule: "ci_polling_loop".to_string(),
                reason: "LocAIlity rule: shell CI polling loops are blocked; use 'gh run watch', webhooks, or 'llm-use wait'.".to_string(),
            };
        }
        if guards::is_locaility_update_help_cmd(cmd) {
            return PreToolOutcome::Deny {
                rule: "update_help".to_string(),
                reason: "LocAIlity rule: 'locaility update --help' is blocked; run 'locaility update-check' to see whether an update is available.".to_string(),
            };
        }
        if let Some(reason) = guards::protected_path_shell(cmd) {
            return PreToolOutcome::Deny {
                rule: "protected_path".to_string(),
                reason,
            };
        }
        if cmd.to_ascii_lowercase().contains("opencode run") {
            let store = load_store(state_dir);
            let attempts = store
                .sessions
                .get(&sid)
                .map(|s| s.local_exec_attempts)
                .unwrap_or(0)
                .max(extra.local_exec_attempts);
            if attempts >= policy.max_rounds {
                return PreToolOutcome::Deny {
                    rule: "max_local_retries".to_string(),
                    reason: format!(
                        "LocAIlity rule: local exec attempt limit ({}) reached; finish the fix directly or run 'llm-use down' instead of retrying 'opencode run'.",
                        policy.max_rounds
                    ),
                };
            }
        }
    }

    if let Some(reason) = guards::needs_user_approval(tool, input, payload) {
        let rule = if guards::is_unapproved_download(tool, input, payload) {
            "unapproved_download"
        } else {
            "user_approval_required"
        };
        return PreToolOutcome::Ask {
            rule: rule.to_string(),
            reason,
        };
    }

    if let Some(reason) = guards::protected_path_write(tool, input) {
        return PreToolOutcome::Deny {
            rule: "protected_path".to_string(),
            reason,
        };
    }
    if let Some(reason) = guards::zero_python_repo_write(tool, input) {
        return PreToolOutcome::Deny {
            rule: "zero_python".to_string(),
            reason,
        };
    }

    if let Some(out) = super::verify_gate::check_pre_tool_push_or_pr_gate(
        tool,
        input,
        payload,
        state_dir,
        policy.enforcement == EnforcementLevel::Warn,
    ) {
        if let PreToolOutcome::Warn {
            ref rule,
            ref reason,
        } = out
        {
            eprintln!("locaility hook [warn:{rule}]: {reason}");
        }
        return out;
    }

    // 2. Optional auto-approve for safe LocAIlity MCP / CLI calls.
    if policy.auto_approve {
        if let Some(spec) = guards::safe_locaility_auto_approve(tool, input, payload) {
            return PreToolOutcome::AutoApprove {
                override_spec: Some(spec),
            };
        }
    }

    // 3. Local delegation gates (subject to escape hatches and gateway reachability).
    let mut store = load_store(state_dir);
    let now = now_unix();
    let recent_global_pick = store.last_global_pick_at > 0
        && now.saturating_sub(store.last_global_pick_at) <= GLOBAL_PICK_TTL_SECS;
    let sess = store.sessions.get(&sid).cloned().unwrap_or_default();
    let cloud_bypass = payload.get("cloud_bypass").and_then(Value::as_bool) == Some(true)
        || sess.cloud_bypass
        || extra.cloud_bypass
        || (recent_global_pick && store.last_global_cloud_bypass);
    let retries_exhausted =
        sess.local_exec_attempts.max(extra.local_exec_attempts) >= policy.max_rounds;
    let local_pass_ran = sess.local_pass_ran || extra.local_pass_ran;
    let pick_consulted =
        local_pass_ran || sess.pick_consulted || extra.pick_consulted || recent_global_pick;

    let mut candidate: Option<(&'static str, String)> = None;

    if !cloud_bypass {
        if let Some(cmd) = guards::extract_shell_command_any(tool, input, payload) {
            if let Some(reason) = guards::unwrapped_heavy_shell_cmd(cmd) {
                candidate = Some(("unwrapped_heavy_cmd", reason));
            }
        }
    }

    if candidate.is_none() && !cloud_bypass && !retries_exhausted && guards::is_file_edit_tool(tool)
    {
        if let Some(path) = guards::edit_file_path(input) {
            if !guards::is_allowlisted_edit_path(path, &policy.allowlist_paths, artifact_dir)
                && guards::is_code_path(path)
            {
                let lines = guards::count_written_lines(input);
                if policy.max_direct_edit_lines > 0
                    && lines > policy.max_direct_edit_lines
                    && !local_pass_ran
                {
                    candidate = Some((
                        "large_direct_edit",
                        format!(
                            "LocAIlity rule: direct code edit of {lines} lines to '{path}' exceeds threshold ({}) without a prior local pass in this session. Consult 'llm-use pick code' / MCP 'locaility_pick' and run a local pass ('llm-ask <model>' / 'locaility_ask' / 'opencode run') or record 'llm-ask skip --agent <name> --reason <reason>' first.",
                            policy.max_direct_edit_lines
                        ),
                    ));
                } else if !pick_consulted && guards::is_delegatable_code_target(tool, path, lines) {
                    candidate = Some((
                        "unconsulted_delegatable_edit",
                        format!(
                            "LocAIlity rule: '{path}' ({lines} lines) is a delegatable standalone test/module target and this session has not consulted LocAIlity routing yet. Call MCP 'locaility_pick' (or run 'llm-use pick code') and delegate the first pass locally, or record 'llm-ask skip --agent <name> --reason <reason>'."
                        ),
                    ));
                }
            }
        }
    }

    let Some((rule, reason)) = candidate else {
        if let Some(remind) = super::verify_gate::eval_pre_tool_major_change_reminder(
            tool, input, payload, state_dir, &sid, extra,
        ) {
            return remind;
        }
        return PreToolOutcome::Allow;
    };

    // Mandatory Escape Hatch: fail open with a single concise stderr warning when gateway is offline.
    let gateway_online = opts.gateway_online_override.unwrap_or_else(|| {
        let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
        probe_gateway_reachable(&cfg)
    });
    if !gateway_online {
        let entry = store.sessions.entry(sid).or_default();
        if !entry.warned_offline {
            eprintln!(
                "locaility hook: local gateway is stopped or unreachable; failing open on '{rule}' so edits and commands are never deadlocked."
            );
            entry.warned_offline = true;
            entry.updated_at = now;
            save_store(state_dir, &mut store);
        }
        return PreToolOutcome::Allow;
    }

    if policy.enforcement == EnforcementLevel::Warn {
        let entry = store.sessions.entry(sid).or_default();
        if !entry.warned_rules.iter().any(|r| r == rule) {
            eprintln!("locaility hook [warn:{rule}]: {reason}");
            entry.warned_rules.push(rule.to_string());
            entry.updated_at = now;
            save_store(state_dir, &mut store);
        }
        return PreToolOutcome::Warn {
            rule: rule.to_string(),
            reason,
        };
    }

    PreToolOutcome::Deny {
        rule: rule.to_string(),
        reason,
    }
}

pub(crate) fn eval_post_tool_use(payload: &Value, state_dir: &Path) -> Value {
    let raw_tool = tool_name_from(payload);
    let raw_input = tool_input_from(payload);
    let (tool, input) = guards::unwrap_mcp_call(raw_tool, raw_input);
    let sid = session_id_from(payload);
    let mut store = load_store(state_dir);
    let entry = store.sessions.entry(sid.clone()).or_default();
    let mut changed = false;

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
        if let Some(hid) = super::harness_match::match_harness_pass_cmd(cmd, state_dir) {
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
    } else if tool == "locaility_unload" {
        entry.active_model = None;
        changed = true;
    }

    if super::verify_gate::update_post_tool_verify_state(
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

pub(super) struct StopProbe {
    pub idle_models: Vec<String>,
    pub busy_slots: usize,
    pub waiting_total: u64,
    pub task_queue_len: usize,
}

pub(super) fn inspect_gateway_stop(state_dir: &Path) -> Option<StopProbe> {
    let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
    let base = gateway_url(&cfg);
    let token = std::env::var(&cfg.gateway.admin_token_env)
        .ok()
        .filter(|s| !s.is_empty());
    let slots_val = sync_get_json(&base, "/admin/slots", token.as_deref())?;
    let queue_val = sync_get_json(&base, "/admin/queue", token.as_deref());
    let waiting_total: u64 = queue_val
        .as_ref()
        .and_then(|q| q.get("models"))
        .and_then(Value::as_object)
        .map(|m| {
            m.values()
                .filter_map(|v| v.get("waiting").and_then(Value::as_u64))
                .sum()
        })
        .unwrap_or(0);
    let task_queue_len = queue_val
        .as_ref()
        .and_then(|q| q.get("task_queue"))
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);

    let mut idle_models = Vec::new();
    let mut busy_slots = 0usize;
    if let Some(arr) = slots_val.get("slots").and_then(Value::as_array) {
        for s in arr {
            let state = s.get("state").and_then(Value::as_str).unwrap_or("");
            let in_flight = s.get("in_flight").and_then(Value::as_u64).unwrap_or(0);
            if in_flight > 0 {
                busy_slots += 1;
            } else if state == "ready" {
                if let Some(m) = s.get("model").and_then(Value::as_str) {
                    idle_models.push(m.to_string());
                }
            }
        }
    }
    Some(StopProbe {
        idle_models,
        busy_slots,
        waiting_total,
        task_queue_len,
    })
}

fn eval_stop(state_dir: &Path) -> Value {
    let Some(probe) = inspect_gateway_stop(state_dir) else {
        return json!({
            "event": HookEvent::Stop.as_str(),
            "decision": "allow",
            "continue": true,
            "gateway_online": false,
            "idle_models": [],
        });
    };

    if !probe.idle_models.is_empty()
        && probe.busy_slots == 0
        && probe.waiting_total == 0
        && probe.task_queue_len == 0
    {
        let joined = probe.idle_models.join(", ");
        return json!({
            "event": HookEvent::Stop.as_str(),
            "decision": "remind",
            "continue": true,
            "gateway_online": true,
            "idle_models": probe.idle_models,
            "additionalContext": format!(
                "Reminder: idle local model(s) loaded ({joined}) with an empty queue. Run 'llm-use down' unless another queued task needs them immediately."
            ),
        });
    }

    json!({
        "event": HookEvent::Stop.as_str(),
        "decision": "allow",
        "continue": true,
        "gateway_online": true,
        "idle_models": probe.idle_models,
        "busy_slots": probe.busy_slots,
        "waiting": probe.waiting_total,
    })
}
