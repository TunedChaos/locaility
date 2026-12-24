// gateway/src/hooks/eval.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Core evaluation logic for `locaility hook <event>` (issue #63).
//!
//! All checks are deterministic and sub-millisecond with zero external runtime
//! dependencies. Gateway probes use short synchronous TCP timeouts and fail open
//! whenever the gateway is stopped or unreachable.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cli_kit::load_config_json;
use crate::cli_use::gateway_url;
use crate::config::Config;
use crate::kit;
use crate::selector;
use crate::version;

use super::probe::{probe_live_slots, sync_get_json};

pub const DEFAULT_MAX_DIRECT_EDIT_LINES: usize = 25;
const MAX_STORED_SESSIONS: usize = 32;

const CODE_EXTENSIONS: &[&str] = &[
    ".rs", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".py", ".go", ".java", ".c", ".cc",
    ".cpp", ".cxx", ".h", ".hpp", ".cs", ".rb", ".swift", ".kt", ".kts", ".scala", ".zig",
    ".svelte", ".vue", ".php", ".sh", ".bash", ".zsh", ".fish", ".sql", ".dart", ".lua",
];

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
            "pre-invocation" | "preinvocation" | "user-prompt-submit" | "userpromptsubmit" => {
                Some(Self::PreInvocation)
            }
            "pre-tool-use" | "pretooluse" => Some(Self::PreToolUse),
            "post-tool-use" | "posttooluse" => Some(Self::PostToolUse),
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
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionState {
    pub local_pass_ran: bool,
    pub local_pass_kind: Option<String>,
    pub active_model: Option<String>,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct HookStore {
    sessions: BTreeMap<String, SessionState>,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn session_id_from(payload: &Value) -> String {
    payload
        .get("session_id")
        .or_else(|| payload.get("sessionId"))
        .or_else(|| payload.get("conversation_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_string()
}

fn load_store(state_dir: &Path) -> HookStore {
    let path = state_dir.join("hook-state.json");
    fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<HookStore>(&s).ok())
        .unwrap_or_default()
}

fn save_store(state_dir: &Path, store: &mut HookStore) {
    while store.sessions.len() > MAX_STORED_SESSIONS {
        let oldest = store
            .sessions
            .iter()
            .min_by_key(|(_, v)| v.updated_at)
            .map(|(k, _)| k.clone());
        if let Some(k) = oldest {
            store.sessions.remove(&k);
        } else {
            break;
        }
    }
    let _ = fs::create_dir_all(state_dir);
    let path = state_dir.join("hook-state.json");
    if let Ok(text) = serde_json::to_string_pretty(store) {
        let _ = kit::atomic_write(&path, text.as_bytes(), None);
    }
}

pub fn evaluate_hook(
    event: HookEvent,
    payload: &Value,
    state_dir: &Path,
    opts: &HookOpts,
) -> Value {
    let raw_cfg = load_config_json(state_dir);
    if raw_cfg.pointer("/hooks/enabled").and_then(Value::as_bool) == Some(false) {
        return json!({
            "event": event.as_str(),
            "decision": "allow",
            "continue": true,
            "disabled": true,
        });
    }
    match event {
        HookEvent::SessionStart => eval_session_start(state_dir),
        HookEvent::PreInvocation => eval_pre_invocation(payload, state_dir),
        HookEvent::PreToolUse => eval_pre_tool_use(payload, state_dir, &raw_cfg, opts),
        HookEvent::PostToolUse => eval_post_tool_use(payload, state_dir),
        HookEvent::Stop => eval_stop(state_dir),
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
    if update_available {
        out["additionalContext"] = json!(format!(
            "LocAIlity update available: {message}. Ask the user before running any update."
        ));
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
    match selector::select_model(&cfg, &slots, &|_| true, &req) {
        Ok(pick) => {
            let pick_tier_s = pick.tier.as_str();
            let slot_s = pick.slot.as_deref().unwrap_or("none");
            let node_s = pick.node.as_deref().unwrap_or("local");
            let hint = format!(
                "LocAIlity routing hint: tier={} pick={} (node={}, slot={}, busy={}, parallel_ready={}, gateway_online={}).",
                pick_tier_s, pick.model, node_s, slot_s, pick.busy, pick.parallel_ready, gateway_online
            );
            json!({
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
                },
                "additionalContext": hint,
            })
        }
        Err(reason) => {
            let hint = format!(
                "LocAIlity routing hint: tier={tier_s} (no local fit: {reason}; gateway_online={gateway_online})."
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

fn tool_name_from(payload: &Value) -> &str {
    payload
        .get("tool_name")
        .or_else(|| payload.get("tool"))
        .or_else(|| payload.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn tool_input_from(payload: &Value) -> &Value {
    payload
        .get("tool_input")
        .or_else(|| payload.get("input"))
        .or_else(|| payload.get("arguments"))
        .unwrap_or(&Value::Null)
}

fn extract_shell_command(input: &Value) -> Option<&str> {
    input
        .get("command")
        .or_else(|| input.get("CommandLine"))
        .or_else(|| input.get("cmd"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn block_response(rule: &str, reason: String) -> Value {
    json!({
        "event": HookEvent::PreToolUse.as_str(),
        "decision": "block",
        "continue": false,
        "rule": rule,
        "reason": reason,
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        }
    })
}

fn is_direct_model_server_cmd(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    let targets = [
        "llama-server",
        "vllm serve",
        "sglang.launch_server",
        "mlx_lm.server",
    ];
    for seg in lower.split(&[';', '\n', '|', '&'][..]) {
        let trimmed = seg.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Skip search, inspection, or doc/git commands mentioning server names.
        let first = trimmed.split_whitespace().next().unwrap_or("");
        if matches!(
            first,
            "rg" | "grep"
                | "egrep"
                | "fgrep"
                | "which"
                | "type"
                | "command"
                | "echo"
                | "printf"
                | "git"
                | "man"
                | "ps"
                | "pgrep"
                | "pkill"
                | "kill"
                | "llm-use"
                | "locaility"
                | "locaility-gateway"
                | "locaility-node"
        ) {
            continue;
        }
        for target in targets {
            if trimmed.starts_with(target)
                || trimmed.contains(&format!("/{target}"))
                || trimmed.contains(&format!(" {target}"))
            {
                return true;
            }
        }
    }
    false
}

fn is_ci_polling_loop(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    let has_loop = lower.contains("while ")
        || lower.contains("until ")
        || lower.contains("for ")
        || lower.starts_with("watch ")
        || lower.contains("; watch ")
        || lower.contains("&& watch ");
    if !has_loop {
        return false;
    }
    let has_ci_target = lower.contains("gh run")
        || lower.contains("gh pr checks")
        || lower.contains("gh workflow")
        || (lower.contains("sleep") && (lower.contains("curl ") || lower.contains("wget ")));
    if !has_ci_target {
        return false;
    }
    if lower.contains("gh run watch") && !lower.contains("sleep") {
        return false;
    }
    lower.contains("sleep") || lower.starts_with("watch ") || lower.contains(" watch ")
}

fn is_unapproved_download_cmd(cmd: &str, payload: &Value) -> bool {
    if payload.get("approved").and_then(Value::as_bool) == Some(true)
        || std::env::var("LOCAILITY_DOWNLOAD_APPROVED").as_deref() == Ok("1")
    {
        return false;
    }
    let lower = cmd.to_ascii_lowercase();
    let mentions_get = lower.contains("llm-find") && lower.contains(" get ");
    let wants_download = lower.contains("--download");
    mentions_get && wants_download
}

fn is_code_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    CODE_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

fn edit_file_path(input: &Value) -> Option<&str> {
    input
        .get("path")
        .or_else(|| input.get("Path"))
        .or_else(|| input.get("file_path"))
        .or_else(|| input.get("TargetFile"))
        .and_then(Value::as_str)
}

fn count_written_lines(input: &Value) -> usize {
    for key in [
        "content",
        "Content",
        "new_string",
        "Replacement",
        "ReplacementContent",
        "CodeContent",
    ] {
        if let Some(s) = input.get(key).and_then(Value::as_str) {
            return s.lines().count();
        }
    }
    for key in ["edits", "Edits", "ReplacementChunks"] {
        if let Some(arr) = input.get(key).and_then(Value::as_array) {
            return arr
                .iter()
                .map(|item| {
                    item.get("Replacement")
                        .or_else(|| item.get("replacement"))
                        .or_else(|| item.get("new_string"))
                        .or_else(|| item.get("ReplacementContent"))
                        .and_then(Value::as_str)
                        .map(|s| s.lines().count())
                        .unwrap_or(0)
                })
                .sum();
        }
    }
    0
}

fn is_file_edit_tool(tool_name: &str) -> bool {
    matches!(
        tool_name.to_ascii_lowercase().as_str(),
        "write_file"
            | "edit_file"
            | "write"
            | "edit"
            | "multiedit"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "create_file"
            | "patch_file"
    )
}

fn eval_pre_tool_use(payload: &Value, state_dir: &Path, raw_cfg: &Value, opts: &HookOpts) -> Value {
    let tool = tool_name_from(payload);
    let input = tool_input_from(payload);

    if let Some(cmd) = extract_shell_command(input) {
        if is_direct_model_server_cmd(cmd) {
            return block_response(
                "direct_model_server",
                "LocAIlity rule: do not launch model servers directly; load and unload models through llm-use or the gateway.".to_string(),
            );
        }
        if is_ci_polling_loop(cmd) {
            return block_response(
                "ci_polling_loop",
                "LocAIlity rule: shell CI polling loops are blocked; use 'gh run watch', webhooks, or 'llm-use wait'.".to_string(),
            );
        }
        if is_unapproved_download_cmd(cmd, payload) {
            return block_response(
                "unapproved_download",
                "LocAIlity rule: model downloads require a dry run and explicit user approval stating target node, download size, memory estimate, and free disk space.".to_string(),
            );
        }
    }

    if tool == "locaility_find_get"
        && input.get("download").and_then(Value::as_bool) == Some(true)
        && payload.get("approved").and_then(Value::as_bool) != Some(true)
        && std::env::var("LOCAILITY_DOWNLOAD_APPROVED").as_deref() != Ok("1")
    {
        return block_response(
            "unapproved_download",
            "LocAIlity rule: locaility_find_get with download=true requires prior dry run and explicit user approval.".to_string(),
        );
    }

    let max_lines = opts
        .max_direct_edit_lines
        .or_else(|| {
            raw_cfg
                .pointer("/hooks/max_direct_edit_lines")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
        })
        .unwrap_or(DEFAULT_MAX_DIRECT_EDIT_LINES);

    if is_file_edit_tool(tool) && max_lines > 0 {
        if let Some(path) = edit_file_path(input) {
            if is_code_path(path) {
                let lines = count_written_lines(input);
                if lines > max_lines {
                    let sid = session_id_from(payload);
                    let store = load_store(state_dir);
                    let ran = store.sessions.get(&sid).is_some_and(|s| s.local_pass_ran);
                    if !ran {
                        return block_response(
                            "large_direct_edit",
                            format!(
                                "LocAIlity rule: direct code edit of {lines} lines to '{path}' exceeds threshold ({max_lines}) without a prior local pass in this session. Run a local pass (llm-ask or local coding harness) or record 'llm-ask skip --reason ...' first."
                            ),
                        );
                    }
                }
            }
        }
    }

    json!({
        "event": HookEvent::PreToolUse.as_str(),
        "decision": "allow",
        "continue": true,
    })
}

fn eval_post_tool_use(payload: &Value, state_dir: &Path) -> Value {
    let tool = tool_name_from(payload);
    let input = tool_input_from(payload);
    let sid = session_id_from(payload);
    let mut store = load_store(state_dir);
    let entry = store.sessions.entry(sid.clone()).or_default();
    let mut changed = false;

    if let Some(cmd) = extract_shell_command(input) {
        let lower = cmd.to_ascii_lowercase();
        let tokens: Vec<&str> = cmd.split_whitespace().collect();
        if lower.contains("llm-ask skip") {
            entry.local_pass_ran = true;
            entry.local_pass_kind = Some("llm-ask-skip".to_string());
            changed = true;
        } else if lower.contains("llm-ask ") || lower.starts_with("llm-ask") {
            entry.local_pass_ran = true;
            entry.local_pass_kind = Some("llm-ask".to_string());
            if let Some(pos) = tokens.iter().position(|t| *t == "llm-ask") {
                if let Some(model) = tokens
                    .get(pos + 1)
                    .copied()
                    .filter(|m| !m.starts_with('-') && *m != "usage" && *m != "skip")
                {
                    entry.active_model = Some(model.to_string());
                }
            }
            changed = true;
        } else if lower.contains("opencode run")
            || lower.contains("aider ")
            || lower.contains("goose run")
        {
            entry.local_pass_ran = true;
            entry.local_pass_kind = Some("local-harness".to_string());
            changed = true;
        } else if lower.contains("llm-use down") {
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
    } else if matches!(tool, "locaility_ask" | "locaility_skip") {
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

fn eval_stop(state_dir: &Path) -> Value {
    let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
    let base = gateway_url(&cfg);
    let token = std::env::var(&cfg.gateway.admin_token_env)
        .ok()
        .filter(|s| !s.is_empty());
    let Some(slots_val) = sync_get_json(&base, "/admin/slots", token.as_deref()) else {
        // Gateway stopped or unreachable: strictly fail open.
        return json!({
            "event": HookEvent::Stop.as_str(),
            "decision": "allow",
            "continue": true,
            "gateway_online": false,
            "idle_models": [],
        });
    };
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

    if !idle_models.is_empty() && busy_slots == 0 && waiting_total == 0 && task_queue_len == 0 {
        let joined = idle_models.join(", ");
        return json!({
            "event": HookEvent::Stop.as_str(),
            "decision": "remind",
            "continue": true,
            "gateway_online": true,
            "idle_models": idle_models,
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
        "idle_models": idle_models,
        "busy_slots": busy_slots,
        "waiting": waiting_total,
    })
}
