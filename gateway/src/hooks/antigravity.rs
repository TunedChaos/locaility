// gateway/src/hooks/antigravity.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Strict Antigravity protojson evaluation for
//! `locaility hook <event> --format antigravity`.
//!
//! Antigravity expects a minimal protojson shape: only the keys it documents
//! are emitted and nothing else. All guard logic is delegated to
//! `super::guards`, so both hook formats enforce identical rules with zero
//! duplication. Every check fails open when the gateway is stopped.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::Config;
use crate::kit;
use crate::node_transport;
use crate::runtime;
use crate::selector;
use crate::version;

use super::eval::{inspect_gateway_stop, HookEvent, HookOpts, DEFAULT_MAX_DIRECT_EDIT_LINES};
use super::guards;
use super::probe::probe_live_slots;

/// Per-conversation hook state persisted inside `<artifact_dir>/scratch/.locaility_hook_state.json`.
/// Supports both legacy flat objects and conversation-keyed maps for drop-in compatibility.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AgState {
    #[serde(default)]
    last_prompt_hash: Option<String>,
    #[serde(default)]
    local_pass_ran: bool,
    #[serde(default)]
    model_loaded: bool,
    #[serde(default)]
    local_exec_attempts: u32,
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

/// Resolve the event from the explicit CLI argument or the payload's
/// `hookEventName`. Returns `None` when neither identifies a known event.
fn resolve_event(event_opt: Option<HookEvent>, payload: &Value) -> Option<HookEvent> {
    if let Some(event) = event_opt {
        return Some(event);
    }
    payload
        .get("hookEventName")
        .and_then(Value::as_str)
        .and_then(HookEvent::parse)
}

fn ag_tool_name(payload: &Value) -> String {
    payload
        .pointer("/toolCall/name")
        .or_else(|| payload.get("tool_name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn ag_tool_args(payload: &Value) -> Value {
    payload
        .pointer("/toolCall/args")
        .or_else(|| payload.get("tool_input"))
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()))
}

fn max_exec_attempts() -> u32 {
    std::env::var("LOCAILITY_MAX_EXEC_ATTEMPTS")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(5)
}

fn max_direct_lines(opts: &HookOpts) -> usize {
    opts.max_direct_edit_lines
        .unwrap_or(DEFAULT_MAX_DIRECT_EDIT_LINES)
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
    match event {
        HookEvent::SessionStart => ag_session_start(state_dir),
        HookEvent::PreInvocation => ag_pre_invocation(payload, state_dir),
        HookEvent::PreToolUse => ag_pre_tool_use(payload, opts),
        HookEvent::PostToolUse => ag_post_tool_use(payload),
        HookEvent::Stop => ag_stop(payload, state_dir),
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

fn ag_session_start(state_dir: &Path) -> Value {
    let res = version::update_check(state_dir, None, false);
    let status = res
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("skipped");
    let detail = res.get("message").and_then(Value::as_str).unwrap_or("");
    let mut msg = "LocAIlity local-first rules: prefer local models even if queueing and waiting (never take over on cloud just because a slot is busy); pick models via 'llm-use pick <task>' / 'llm-ask auto --task <task>' + opencode for local work, run 'locaility review-packet', use 'llm-use run --errors-only', use browser-harness/kwin-mcp for visual checks, run 'llm-use down' when done, and ask before any model download.".to_string();
    if status == "update-available" {
        msg.push_str(&format!(
            " Notice: {detail}. Ask the user before running any update."
        ));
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
        Ok(pick) => format!(
            "LocAIlity routing hint: tier={} pick={} (node={}, slot={}, busy={}, parallel_ready={}, gateway_online={}).{}",
            pick.tier.as_str(),
            pick.model,
            pick.node.as_deref().unwrap_or("local"),
            pick.slot.as_deref().unwrap_or("none"),
            pick.busy,
            pick.parallel_ready,
            gateway_online,
            fleet_suffix
        ),
        Err(reason) => format!(
            "LocAIlity routing hint: tier={tier_s} (no local fit: {reason}; gateway_online={gateway_online}).{fleet_suffix}"
        ),
    }
}

fn ag_pre_invocation(payload: &Value, state_dir: &Path) -> Value {
    // Only the first invocation of a conversation gets a routing hint.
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
    // Dedupe by prompt hash; a new prompt resets the local exec attempt counter.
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

fn is_opencode_run(cmd: &str) -> bool {
    cmd.to_ascii_lowercase().contains("opencode run")
}

fn classify_shell_pass(cmd: &str) -> (bool, Option<bool>) {
    let lower = cmd.to_ascii_lowercase();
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
        {
            pass_ran = true;
            loaded_change = Some(true);
            continue;
        }
        if let Some(pos) = tokens.iter().position(|t| t.ends_with("llm-ask")) {
            let sub = tokens.get(pos + 1).copied().unwrap_or("");
            if sub != "usage" {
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
            if sub == "down" || (sub == "run" && !tokens[pos + 1..].contains(&"--keep-loaded")) {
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
                pass_ran = true;
                loaded_change = Some(true);
            }
        }
    }
    (pass_ran, loaded_change)
}

fn is_scratch_or_artifact_path(path: &str, artifact: Option<&Path>) -> bool {
    if path.contains("/scratch/") {
        return true;
    }
    let Some(artifact) = artifact else {
        return false;
    };
    let expanded = runtime::expand_home(path);
    expanded.starts_with(artifact)
}

fn ag_pre_tool_use(payload: &Value, opts: &HookOpts) -> Value {
    let raw_tool = ag_tool_name(payload);
    let raw_input = ag_tool_args(payload);
    let (tool_ref, input_ref) = guards::unwrap_mcp_call(&raw_tool, &raw_input);
    let tool = tool_ref.to_string();
    let input = input_ref.clone();
    let artifact = artifact_dir(payload);

    let cid = conv_id(payload);
    if let Some(cmd) = guards::extract_shell_command(&input) {
        if guards::is_direct_model_server_cmd(cmd) {
            return deny(
                "LocAIlity rule: do not launch model servers directly; load and unload models through llm-use or the gateway.",
            );
        }
        if guards::is_ci_polling_loop(cmd) {
            return deny(
                "LocAIlity rule: shell CI polling loops are blocked; use 'gh run watch', webhooks, or 'llm-use wait'.",
            );
        }
        if guards::is_locaility_update_help_cmd(cmd) {
            return deny(
                "LocAIlity rule: 'locaility update --help' is blocked; run 'locaility update-check' to see whether an update is available.",
            );
        }
        if let Some(reason) = guards::protected_path_shell(cmd) {
            return deny(&reason);
        }
        if is_opencode_run(cmd) {
            let attempts = artifact
                .as_ref()
                .map(|a| load_state(a, cid).local_exec_attempts)
                .unwrap_or(0);
            if attempts >= max_exec_attempts() {
                return deny(
                    "LocAIlity rule: local exec attempt limit reached; run 'llm-use down' or finish the task instead of retrying 'opencode run'.",
                );
            }
        }
    }

    if let Some(reason) = guards::needs_user_approval(&tool, &input, payload) {
        return json!({"decision": "force_ask", "reason": reason});
    }

    if let Some(reason) = guards::protected_path_write(&tool, &input) {
        return deny(&reason);
    }
    if let Some(reason) = guards::zero_python_repo_write(&tool, &input) {
        return deny(&reason);
    }

    if guards::is_file_edit_tool(&tool) {
        if let Some(path) = guards::edit_file_path(&input) {
            if guards::is_code_path(path) {
                let lines = guards::count_written_lines(&input);
                if lines > max_direct_lines(opts) {
                    let local_pass = artifact
                        .as_ref()
                        .map(|a| load_state(a, cid).local_pass_ran)
                        .unwrap_or(false);
                    if !local_pass && !is_scratch_or_artifact_path(path, artifact.as_deref()) {
                        return deny(&format!(
                            "LocAIlity rule: direct code edit of {lines} lines to '{path}' exceeds threshold without a prior local pass. Run a local pass (llm-ask or local coding harness) first."
                        ));
                    }
                }
            }
        }
    }

    json!({"decision": "allow"})
}

fn deny(reason: &str) -> Value {
    json!({"decision": "deny", "reason": reason})
}

fn ag_post_tool_use(payload: &Value) -> Value {
    let Some(artifact) = artifact_dir(payload) else {
        return json!({});
    };
    let cid = conv_id(payload);
    let raw_tool = ag_tool_name(payload);
    let raw_input = ag_tool_args(payload);
    let (tool_ref, input_ref) = guards::unwrap_mcp_call(&raw_tool, &raw_input);
    let tool = tool_ref.to_string();
    let input = input_ref.clone();
    let mut state = load_state(&artifact, cid);
    let mut changed = false;

    if let Some(cmd) = guards::extract_shell_command(&input) {
        let (pass_ran, loaded_change) = classify_shell_pass(cmd);
        if pass_ran {
            state.local_pass_ran = true;
            changed = true;
        }
        if is_opencode_run(cmd) {
            state.local_exec_attempts += 1;
            changed = true;
        }
        if let Some(loaded) = loaded_change {
            state.model_loaded = loaded;
            changed = true;
        }
    } else if matches!(tool.as_str(), "locaility_ask" | "locaility_skip") {
        state.local_pass_ran = true;
        if tool == "locaility_ask" {
            state.model_loaded = true;
        }
        changed = true;
    } else if tool == "locaility_unload" {
        state.model_loaded = false;
        changed = true;
    }

    if changed {
        save_state(&artifact, cid, &state);
    }
    json!({})
}

fn ag_stop(payload: &Value, state_dir: &Path) -> Value {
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
    if !load_state(&artifact, cid).model_loaded {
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
