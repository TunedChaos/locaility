// gateway/src/hooks/adapters.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure JSON output format adapters for `locaility hook <event>` across
//! Antigravity, Claude Code, Cursor, Gemini CLI, and the default JSON contract.
//!
//! Every encoder in this module is side-effect free and writes zero stdout so
//! strict JSON-only hook hosts (Gemini CLI, Antigravity protojson, Cursor, and
//! Claude Code) never receive non-JSON bytes on stdout.

use serde_json::{json, Value};

use super::eval::HookEvent;

/// Host hook wire format selected via `--format` or payload auto-detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookFormat {
    Default,
    Antigravity,
    Claude,
    Cursor,
    Gemini,
}

impl HookFormat {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "default" | "locaility" | "native" => Some(Self::Default),
            "antigravity" | "agy" => Some(Self::Antigravity),
            "claude" | "claude-code" | "claude_code" => Some(Self::Claude),
            "cursor" => Some(Self::Cursor),
            "gemini" | "gemini-cli" | "gemini_cli" => Some(Self::Gemini),
            _ => None,
        }
    }
}

/// Normalized policy verdict for a `PreToolUse` / `BeforeTool` evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreToolOutcome {
    Allow,
    AutoApprove { override_spec: Option<String> },
    Warn { rule: String, reason: String },
    Ask { rule: String, reason: String },
    Deny { rule: String, reason: String },
}

fn claude_decision(decision: &str, reason: &str) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": decision,
            "permissionDecisionReason": reason,
        }
    })
}

pub fn encode_antigravity_pre_tool(outcome: &PreToolOutcome) -> Value {
    match outcome {
        PreToolOutcome::Allow => json!({ "decision": "allow" }),
        PreToolOutcome::AutoApprove { override_spec } => match override_spec {
            Some(spec) if !spec.trim().is_empty() => {
                json!({ "decision": "allow", "permissionOverrides": [spec] })
            }
            _ => json!({ "decision": "allow" }),
        },
        PreToolOutcome::Warn { .. } => json!({ "decision": "allow" }),
        PreToolOutcome::Ask { reason, .. } => json!({ "decision": "force_ask", "reason": reason }),
        PreToolOutcome::Deny { reason, .. } => json!({ "decision": "deny", "reason": reason }),
    }
}

pub fn encode_claude_pre_tool(outcome: &PreToolOutcome) -> Value {
    match outcome {
        PreToolOutcome::Allow => json!({}),
        PreToolOutcome::AutoApprove { .. } => claude_decision(
            "allow",
            "Auto-approved safe LocAIlity routing/execution call",
        ),
        PreToolOutcome::Warn { reason, .. } => json!({ "systemMessage": reason }),
        PreToolOutcome::Ask { reason, .. } => claude_decision("ask", reason),
        PreToolOutcome::Deny { reason, .. } => claude_decision("deny", reason),
    }
}

/// Cursor `preToolUse` / `beforeShellExecution` / `beforeMCPExecution` encoder.
/// Never emits `"ask"` in `preToolUse`; approval gates return actionable `"deny"`.
pub fn encode_cursor_pre_tool(outcome: &PreToolOutcome) -> Value {
    match outcome {
        PreToolOutcome::Allow | PreToolOutcome::AutoApprove { .. } => {
            json!({ "permission": "allow" })
        }
        PreToolOutcome::Warn { reason, .. } => {
            json!({ "permission": "allow", "agent_message": reason })
        }
        PreToolOutcome::Ask { rule, reason } | PreToolOutcome::Deny { rule, reason } => json!({
            "permission": "deny",
            "user_message": format!("LocAIlity ({rule})"),
            "agent_message": reason,
        }),
    }
}

pub fn encode_gemini_pre_tool(outcome: &PreToolOutcome) -> Value {
    match outcome {
        PreToolOutcome::Allow | PreToolOutcome::AutoApprove { .. } => {
            json!({ "decision": "allow" })
        }
        PreToolOutcome::Warn { reason, .. } => {
            json!({ "decision": "allow", "systemMessage": reason })
        }
        PreToolOutcome::Ask { reason, .. } => json!({ "decision": "ask", "reason": reason }),
        PreToolOutcome::Deny { reason, .. } => json!({ "decision": "deny", "reason": reason }),
    }
}

pub fn encode_default_pre_tool(outcome: &PreToolOutcome) -> Value {
    match outcome {
        PreToolOutcome::Allow | PreToolOutcome::AutoApprove { .. } => json!({
            "event": "pre-tool-use",
            "decision": "allow",
            "continue": true,
        }),
        PreToolOutcome::Warn { rule, reason } => json!({
            "event": "pre-tool-use",
            "decision": "allow",
            "continue": true,
            "warn": true,
            "rule": rule,
            "reason": reason,
        }),
        PreToolOutcome::Ask { rule, reason } | PreToolOutcome::Deny { rule, reason } => json!({
            "event": "pre-tool-use",
            "decision": "block",
            "continue": false,
            "rule": rule,
            "reason": reason,
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": reason,
            }
        }),
    }
}

pub fn encode_pre_tool(format: HookFormat, outcome: &PreToolOutcome) -> Value {
    match format {
        HookFormat::Default => encode_default_pre_tool(outcome),
        HookFormat::Antigravity => encode_antigravity_pre_tool(outcome),
        HookFormat::Claude => encode_claude_pre_tool(outcome),
        HookFormat::Cursor => encode_cursor_pre_tool(outcome),
        HookFormat::Gemini => encode_gemini_pre_tool(outcome),
    }
}

fn context_of(default_out: &Value) -> Option<String> {
    default_out
        .get("additionalContext")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn claude_event_name(event: HookEvent) -> &'static str {
    match event {
        HookEvent::SessionStart => "SessionStart",
        HookEvent::PreInvocation => "UserPromptSubmit",
        HookEvent::PreToolUse => "PreToolUse",
        HookEvent::PostToolUse => "PostToolUse",
        HookEvent::Stop => "Stop",
    }
}

/// Reshape a default `SessionStart`, `PreInvocation`, `PostToolUse`, or `Stop`
/// response for `Claude`, `Cursor`, or `Gemini`.
pub fn format_non_pre_tool(format: HookFormat, event: HookEvent, default_out: Value) -> Value {
    if format == HookFormat::Default || format == HookFormat::Antigravity {
        return default_out;
    }
    let Some(context) = context_of(&default_out) else {
        return json!({});
    };
    match format {
        HookFormat::Claude if event == HookEvent::Stop => json!({ "systemMessage": context }),
        HookFormat::Claude => json!({
            "hookSpecificOutput": {
                "hookEventName": claude_event_name(event),
                "additionalContext": context,
            }
        }),
        HookFormat::Cursor => match event {
            HookEvent::SessionStart => json!({ "additional_context": context }),
            _ => json!({}),
        },
        HookFormat::Gemini => json!({ "systemMessage": context }),
        HookFormat::Default | HookFormat::Antigravity => default_out,
    }
}
