// crates/locaility-domain/src/hooks/antigravity.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Strict Antigravity protojson evaluation for
//! `locaility hook <event> --format antigravity`.
//!
//! Antigravity expects a minimal protojson shape: only the keys it documents
//! are emitted and nothing else. All `PreToolUse` policy decisions and
//! escape hatches are delegated to `super::eval::decide_pre_tool_outcome` and
//! `super::adapters::encode_antigravity_pre_tool`, so every harness enforces
//! identical rules with zero duplication.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cli_kit::load_config_json;
use crate::config::Config;
use crate::kit;
use crate::node_transport;
use crate::runtime;
use crate::selector;
use crate::setup::enforce::{resolve_hooks_policy, EnforcementLevel};
use crate::version;

use super::adapters::{encode_antigravity_pre_tool, HookFormat};
use super::eval::{
    decide_pre_tool_outcome, eval_post_tool_use, tool_input_from, tool_name_from,
    ExtraSessionFlags, HookEvent, HookOpts,
};
use super::guards;
use super::probe::probe_live_slots;
use super::subagent::{
    gateway_online_for_hook, inspect_gateway_stop, payload_marks_subagent, SUBAGENT_MANDATE_TAG,
    SUBAGENT_UNUSED_REASON,
};
use crate::setup::enforce::SubagentPolicy;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AgState {
    #[serde(default)]
    last_prompt_hash: Option<String>,
    #[serde(default)]
    is_subagent: bool,
    #[serde(default)]
    pick_consulted: bool,
    #[serde(default)]
    local_pass_ran: bool,
    #[serde(default)]
    local_run_ran: bool,
    #[serde(default)]
    cloud_bypass: bool,
    #[serde(default)]
    model_loaded: bool,
    #[serde(default)]
    local_exec_attempts: u32,
    #[serde(default)]
    dirty_code_files: Vec<String>,
    #[serde(default)]
    dirty_code_lines: usize,
    #[serde(default)]
    reminded_major_change: bool,
    #[serde(default)]
    subagent_stop_reminded: bool,
}

fn conv_id(payload: &Value) -> &str {
    payload
        .get("conversationId")
        .or_else(|| payload.get("session_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
}

fn state_path(artifact_dir: &Path) -> PathBuf {
    artifact_dir
        .join("scratch")
        .join(".locaility_hook_state.json")
}

fn load_state(artifact_dir: &Path, cid: &str) -> AgState {
    let Ok(raw) = fs::read_to_string(state_path(artifact_dir)) else {
        return AgState::default();
    };
    if let Ok(map) = serde_json::from_str::<BTreeMap<String, AgState>>(&raw) {
        if let Some(st) = map.get(cid) {
            return st.clone();
        }
    }
    serde_json::from_str(&raw).unwrap_or_default()
}

fn save_state(artifact_dir: &Path, cid: &str, state: &AgState) {
    let path = state_path(artifact_dir);
    let mut map: BTreeMap<String, AgState> = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    map.insert(cid.to_string(), state.clone());
    if let Ok(text) = serde_json::to_string_pretty(&map) {
        let _ = kit::atomic_write(&path, text.as_bytes(), None);
    }
}

fn artifact_dir(payload: &Value) -> Option<PathBuf> {
    payload
        .get("artifactDirectoryPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn resolve_event(event_opt: Option<HookEvent>, payload: &Value) -> Option<HookEvent> {
    if let Some(event) = event_opt {
        return Some(event);
    }
    payload
        .get("hookEventName")
        .and_then(Value::as_str)
        .and_then(HookEvent::parse)
}

/// Entry point for the strict Antigravity protojson evaluator.
pub fn evaluate_antigravity(
    event_opt: Option<HookEvent>,
    payload: &Value,
    state_dir: &Path,
    opts: &HookOpts,
) -> Value {
    let Some(event) = resolve_event(event_opt, payload) else {
        return json!({});
    };
    let raw_cfg = load_config_json(state_dir);
    let policy = resolve_hooks_policy(&raw_cfg, opts.max_direct_edit_lines);
    if policy.enforcement == EnforcementLevel::Off {
        return match event {
            HookEvent::PreToolUse => json!({"decision": "allow"}),
            _ => json!({}),
        };
    }
    match event {
        HookEvent::SessionStart | HookEvent::SubagentStart => ag_session_start(state_dir),
        HookEvent::PreInvocation => ag_pre_invocation(payload, state_dir),
        HookEvent::PreToolUse => ag_pre_tool_use(payload, state_dir, &raw_cfg, opts),
        HookEvent::PostToolUse => ag_post_tool_use(payload, state_dir),
        HookEvent::SubagentStop | HookEvent::Stop => ag_stop(payload, state_dir, &policy, opts),
    }
}

fn register_ci_webhook() {
    let addr_ok = std::env::var("ANTIGRAVITY_LS_ADDRESS")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    let csrf_ok = std::env::var("ANTIGRAVITY_CSRF_TOKEN")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    if !addr_ok || !csrf_ok {
        return;
    }
    let bin = runtime::expand_home("~/.local/bin/locaility-ci-webhook");
    if !bin.exists() {
        return;
    }
    let _ = std::process::Command::new(bin)
        .arg("--register-antigravity")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// One-time `SessionStart` context injection (replaces repetitive per-turn
/// `PreInvocation` `injectSteps` that bloat conversation history).
fn ag_session_start(state_dir: &Path) -> Value {
    let res = version::update_check_with_hook(
        state_dir,
        None,
        false,
        Some(crate::harness::intel_sync::maybe_trigger_weekly_intel_background),
    );
    let status = res
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("skipped");
    let detail = res.get("message").and_then(Value::as_str).unwrap_or("");
    let h_hint = super::harness_match::session_harness_cmd_hint(state_dir);
    let mut msg = format!(
        "LocAIlity local-first enforcement active: consult MCP 'locaility_pick' / 'locaility_plan' (or 'llm-use pick <task>') before delegatable code edits or subagent spawns, delegate first passes via 'locaility_ask' / 'llm-ask' / '{h_hint}', ensure any spawned subagent is LocAIlity-capable ('self') and also routes work through LocAIlity, wrap builds/tests/linters in 'llm-use run --errors-only -- <cmd>' (or 'locaility_run'), review with 'locaility review-packet', run 'llm-use down' when done, and ask before any model download."
    );
    if status == "update-available" {
        msg.push_str(&format!(
            " Notice: {detail}. Ask the user before running any update."
        ));
    }
    if let Some(radar) = super::harness_match::build_session_start_radar_notice(state_dir) {
        msg.push(' ');
        msg.push_str(&radar);
    }
    register_ci_webhook();
    json!({
        "injectSteps": [
            {"systemMessage": {"systemMessage": msg}}
        ]
    })
}

fn extract_user_request(line: &str) -> Option<String> {
    if !line.contains("USER_INPUT") {
        return None;
    }
    let open = "<USER_REQUEST>";
    let start = line.find(open)? + open.len();
    let rest = &line[start..];
    let end = rest.find("</USER_REQUEST>")?;
    let inner = rest[..end].trim();
    (!inner.is_empty()).then(|| inner.to_string())
}

fn latest_user_request(artifact: &Path, payload: &Value) -> String {
    let transcript = artifact
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    if let Ok(mut file) = fs::File::open(&transcript) {
        if let Ok(meta) = file.metadata() {
            let tail_offset = meta.len().saturating_sub(262_144);
            let _ = file.seek(SeekFrom::Start(tail_offset));
            let mut buf = Vec::new();
            if file.read_to_end(&mut buf).is_ok() {
                let text = String::from_utf8_lossy(&buf);
                for line in text.lines().rev() {
                    if let Some(req) = extract_user_request(line) {
                        return req;
                    }
                }
            }
        }
    }
    payload
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn routing_hint(prompt: &str, state_dir: &Path) -> String {
    let (tier, _) = selector::task_target_tier(prompt);
    let tier_s = tier.as_str();
    let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
    let (gateway_online, slots) = probe_live_slots(&cfg);
    if cfg.models.is_empty() {
        return format!(
            "LocAIlity routing hint: tier={tier_s}, no local models configured (gateway_online={gateway_online})."
        );
    }
    let req = selector::PickRequest {
        task: (!prompt.trim().is_empty()).then(|| prompt.to_string()),
        tier: None,
        allow_swap: false,
        require_downloaded: false,
        memory_budget_gib: None,
        ..selector::PickRequest::default()
    };
    let fleet_suffix = super::fleet::summarize_fleet(&cfg, &slots)
        .map(|f| f.hint_suffix)
        .unwrap_or_default();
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
            let h_suf = pick
                .harness
                .as_deref()
                .map(|h| format!(", harness={h}"))
                .unwrap_or_default();
            let upgrade_suf = pick
                .recommended_harness_install
                .as_ref()
                .map(|p| format!(" {}", crate::harness::upgrade_advisor::format_agent_upgrade_prompt(p)))
                .unwrap_or_default();
            format!(
                "LocAIlity routing hint: tier={} pick={}{} (node={}, slot={}, busy={}, parallel_ready={}, gateway_online={}).{}{}",
                pick.tier.as_str(),
                pick.model,
                h_suf,
                pick.node.as_deref().unwrap_or("local"),
                pick.slot.as_deref().unwrap_or("none"),
                pick.busy,
                pick.parallel_ready,
                gateway_online,
                fleet_suffix,
                upgrade_suf
            )
        }
        Err(reason) => format!(
            "LocAIlity routing hint: tier={tier_s} (no local fit: {reason}; gateway_online={gateway_online}).{fleet_suffix}"
        ),
    }
}

/// Kept for backward compatibility if a custom `hooks.json` still lists `PreInvocation`;
/// generated Antigravity `hooks.json` configs omit `PreInvocation` in favor of `SessionStart`.
fn ag_pre_invocation(payload: &Value, state_dir: &Path) -> Value {
    if let Some(num) = payload.get("invocationNum").and_then(Value::as_u64) {
        if num != 0 {
            return json!({});
        }
    }
    let Some(artifact) = artifact_dir(payload) else {
        return json!({});
    };
    let prompt = latest_user_request(&artifact, payload);
    if prompt.trim().is_empty() {
        return json!({});
    }
    let cid = conv_id(payload);
    let hash = node_transport::sha256_hex(prompt.as_bytes());
    let mut state = load_state(&artifact, cid);
    if state.last_prompt_hash.as_deref() == Some(hash.as_str()) {
        return json!({});
    }
    state.last_prompt_hash = Some(hash);
    state.local_exec_attempts = 0;
    save_state(&artifact, cid, &state);

    let hint = routing_hint(&prompt, state_dir);
    json!({
        "injectSteps": [
            {"systemMessage": {"systemMessage": hint}}
        ],
        "terminationBehavior": ""
    })
}

fn ag_pre_tool_use(payload: &Value, state_dir: &Path, raw_cfg: &Value, opts: &HookOpts) -> Value {
    let artifact = artifact_dir(payload);
    let cid = conv_id(payload);
    let is_sub_hint = payload_marks_subagent(payload)
        || artifact
            .as_deref()
            .is_some_and(|a| latest_user_request(a, payload).contains(SUBAGENT_MANDATE_TAG));
    let extra = artifact.as_deref().map(|a| {
        let st = load_state(a, cid);
        ExtraSessionFlags {
            is_subagent: st.is_subagent || is_sub_hint,
            local_pass_ran: st.local_pass_ran,
            pick_consulted: st.pick_consulted,
            cloud_bypass: st.cloud_bypass,
            local_exec_attempts: st.local_exec_attempts,
            dirty_code_files: st.dirty_code_files.len(),
            dirty_code_lines: st.dirty_code_lines,
            reminded_major_change: st.reminded_major_change,
        }
    });
    let outcome = decide_pre_tool_outcome(
        HookFormat::Antigravity,
        payload,
        state_dir,
        raw_cfg,
        opts,
        artifact.as_deref(),
        extra,
    );
    encode_antigravity_pre_tool(&outcome)
}

fn classify_shell_pass(cmd: &str) -> (bool, bool, Option<bool>) {
    let lower = cmd.to_ascii_lowercase();
    let mut pick_ran = false;
    let mut pass_ran = false;
    let mut loaded_change: Option<bool> = None;
    for seg in lower.split(&[';', '\n', '|', '&'][..]) {
        let tokens: Vec<&str> = seg.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }
        if tokens
            .windows(2)
            .any(|w| (w[0].ends_with("opencode") || w[0].ends_with("goose")) && w[1] == "run")
            || tokens[0].ends_with("aider")
            || tokens[0].ends_with("cecli")
        {
            pick_ran = true;
            pass_ran = true;
            loaded_change = Some(true);
            continue;
        }
        if let Some(pos) = tokens.iter().position(|t| t.ends_with("llm-ask")) {
            let sub = tokens.get(pos + 1).copied().unwrap_or("");
            if sub != "usage" {
                pick_ran = true;
                pass_ran = true;
                if tokens[pos + 1..].contains(&"--down") {
                    loaded_change = Some(false);
                } else if sub != "skip" {
                    loaded_change = Some(true);
                }
            }
            continue;
        }
        if let Some(pos) = tokens.iter().position(|t| t.ends_with("llm-use")) {
            let sub = tokens.get(pos + 1).copied().unwrap_or("");
            if matches!(sub, "pick" | "plan-task") {
                pick_ran = true;
            } else if sub == "down"
                || (sub == "run" && !tokens[pos + 1..].contains(&"--keep-loaded"))
            {
                loaded_change = Some(false);
            } else if matches!(sub, "load" | "up")
                || (!sub.is_empty()
                    && !sub.starts_with('-')
                    && !matches!(
                        sub,
                        "status"
                            | "list"
                            | "down"
                            | "run"
                            | "release"
                            | "pick"
                            | "wait"
                            | "top"
                            | "cancel"
                            | "gateway"
                            | "plan-task"
                            | "unload"
                    ))
            {
                pick_ran = true;
                pass_ran = true;
                loaded_change = Some(true);
            }
        }
    }
    (pick_ran, pass_ran, loaded_change)
}

fn ag_post_tool_use(payload: &Value, state_dir: &Path) -> Value {
    let _ = eval_post_tool_use(payload, state_dir);
    let Some(artifact) = artifact_dir(payload) else {
        return json!({});
    };
    let cid = conv_id(payload);
    let raw_tool = tool_name_from(payload);
    let raw_input = tool_input_from(payload);
    let (tool, input) = guards::unwrap_mcp_call(raw_tool, raw_input);
    let mut state = load_state(&artifact, cid);
    let mut changed = false;
    if !state.is_subagent
        && (payload_marks_subagent(payload)
            || latest_user_request(&artifact, payload).contains(SUBAGENT_MANDATE_TAG))
    {
        state.is_subagent = true;
        changed = true;
    }

    if payload.get("cloud_bypass").and_then(Value::as_bool) == Some(true)
        || input.get("cloud_bypass").and_then(Value::as_bool) == Some(true)
    {
        state.cloud_bypass = true;
        state.pick_consulted = true;
        changed = true;
    }

    if let Some(cmd) = guards::extract_shell_command_any(tool, input, payload) {
        let (mut pick_ran, mut pass_ran, mut loaded_change) = classify_shell_pass(cmd);
        let matched_h = super::harness_match::match_harness_pass_cmd(cmd, state_dir);
        if matched_h.is_some() {
            pick_ran = true;
            pass_ran = true;
            loaded_change.get_or_insert(true);
        }
        if pick_ran {
            state.pick_consulted = true;
            changed = true;
        }
        if pass_ran {
            state.local_pass_ran = true;
            changed = true;
        }
        if matched_h.is_some() || cmd.to_ascii_lowercase().contains("opencode run") {
            state.local_exec_attempts = state.local_exec_attempts.saturating_add(1);
            changed = true;
        }
        if cmd.to_ascii_lowercase().contains("llm-use run") {
            state.local_run_ran = true;
            changed = true;
        }
        if let Some(loaded) = loaded_change {
            state.model_loaded = loaded;
            changed = true;
        }
    } else if matches!(
        tool,
        "locaility_pick" | "locaility_plan" | "locaility_profile"
    ) {
        state.pick_consulted = true;
        changed = true;
    } else if matches!(tool, "locaility_ask" | "locaility_skip") {
        state.pick_consulted = true;
        state.local_pass_ran = true;
        if tool == "locaility_ask" {
            state.model_loaded = true;
        }
        changed = true;
    } else if tool == "locaility_run" {
        state.local_run_ran = true;
        changed = true;
    } else if tool == "locaility_unload" {
        state.model_loaded = false;
        changed = true;
    }

    if super::verify_gate::update_post_tool_verify_state(
        tool,
        input,
        payload,
        Some(&artifact),
        &mut state.dirty_code_files,
        &mut state.dirty_code_lines,
        &mut state.reminded_major_change,
    ) {
        changed = true;
    }

    if changed {
        save_state(&artifact, cid, &state);
    }
    json!({})
}

fn ag_stop(
    payload: &Value,
    state_dir: &Path,
    policy: &crate::setup::enforce::HooksPolicyConfig,
    opts: &HookOpts,
) -> Value {
    if payload.get("terminationReason").and_then(Value::as_str) != Some("NO_TOOL_CALL") {
        return json!({});
    }
    if payload.get("continuationActive").and_then(Value::as_bool) == Some(true) {
        return json!({});
    }
    if payload.get("fullyIdle").and_then(Value::as_bool) == Some(false) {
        return json!({});
    }
    let Some(artifact) = artifact_dir(payload) else {
        return json!({});
    };
    let cid = conv_id(payload);
    let mut state = load_state(&artifact, cid);
    let is_sub = state.is_subagent
        || payload_marks_subagent(payload)
        || latest_user_request(&artifact, payload).contains(SUBAGENT_MANDATE_TAG);
    if is_sub
        && policy.subagent_policy != SubagentPolicy::Off
        && !state.subagent_stop_reminded
        && !state.local_pass_ran
        && !state.local_run_ran
        && !state.cloud_bypass
        && gateway_online_for_hook(state_dir, opts)
    {
        state.is_subagent = true;
        state.subagent_stop_reminded = true;
        save_state(&artifact, cid, &state);
        if policy.enforcement == EnforcementLevel::Warn {
            eprintln!("locaility hook [warn:subagent_unused_locaility]: {SUBAGENT_UNUSED_REASON}");
        } else {
            return json!({
                "decision": "continue",
                "reason": SUBAGENT_UNUSED_REASON,
            });
        }
    }
    if !state.reminded_major_change
        && (state.dirty_code_files.len() >= super::verify_gate::MAJOR_CHANGE_FILES
            || state.dirty_code_lines >= super::verify_gate::MAJOR_CHANGE_LINES)
    {
        state.reminded_major_change = true;
        save_state(&artifact, cid, &state);
        return json!({
            "decision": "continue",
            "reason": format!(
                "LocAIlity reminder: {} code file(s) ({} lines) were modified without a local compile/test check. Run incremental compile + tests via `llm-use run --errors-only -- <cmd>` (unloading idle local models first) after each major code change.",
                state.dirty_code_files.len(),
                state.dirty_code_lines
            )
        });
    }
    if !state.model_loaded {
        return json!({});
    }
    let Some(probe) = inspect_gateway_stop(state_dir) else {
        return json!({});
    };
    if probe.idle_models.is_empty()
        || probe.busy_slots != 0
        || probe.waiting_total != 0
        || probe.task_queue_len != 0
    {
        return json!({});
    }
    json!({
        "decision": "continue",
        "reason": "LocAIlity enforcement: a local model is still loaded idle in the gateway. Run `llm-use down` before finishing (unless another queued task needs it right away)."
    })
}
