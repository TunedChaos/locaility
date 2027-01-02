// crates/locaility-domain/src/hooks/install_specs.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Per-platform lifecycle hook JSON descriptors, tool matchers, and idempotent
//! JSON merge/strip helpers for `locaility hooks install|check|remove`.

use serde_json::{json, Map, Value};

use super::install::{
    is_locaility_hook_entry, HookPlatform, AGY_HOOK_GROUP, AGY_POST_TOOL_MATCHER,
    AGY_PRE_TOOL_MATCHER,
};

fn desired_antigravity_group() -> Value {
    json!({
        "SessionStart": [
            {
                "type": "command",
                "command": "locaility hook session-start --format antigravity",
                "timeout": 10
            }
        ],
        "PreToolUse": [
            {
                "matcher": AGY_PRE_TOOL_MATCHER,
                "hooks": [
                    {
                        "type": "command",
                        "command": "locaility hook pre-tool-use --format antigravity",
                        "timeout": 5
                    }
                ]
            }
        ],
        "PostToolUse": [
            {
                "matcher": AGY_POST_TOOL_MATCHER,
                "hooks": [
                    {
                        "type": "command",
                        "command": "locaility hook post-tool-use --format antigravity",
                        "timeout": 5
                    }
                ]
            }
        ],
        "Stop": [
            {
                "type": "command",
                "command": "locaility hook stop --format antigravity",
                "timeout": 5
            }
        ]
    })
}

fn platform_event_entries(platform: HookPlatform) -> Vec<(&'static str, Value)> {
    match platform {
        HookPlatform::Claude => vec![
            (
                "SessionStart",
                json!({"hooks": [{"type": "command", "command": "locaility hook session-start --format claude"}]}),
            ),
            (
                "SubagentStart",
                json!({"hooks": [{"type": "command", "command": "locaility hook subagent-start --format claude"}]}),
            ),
            (
                "PreToolUse",
                json!({
                    "matcher": "Bash|Write|Edit|MultiEdit|mcp__.*|Task|Agent",
                    "hooks": [{"type": "command", "command": "locaility hook pre-tool-use --format claude"}]
                }),
            ),
            (
                "PostToolUse",
                json!({
                    "matcher": "Bash|Write|Edit|MultiEdit|mcp__.*|Task|Agent",
                    "hooks": [{"type": "command", "command": "locaility hook post-tool-use --format claude"}]
                }),
            ),
            (
                "SubagentStop",
                json!({"hooks": [{"type": "command", "command": "locaility hook subagent-stop --format claude"}]}),
            ),
            (
                "Stop",
                json!({"hooks": [{"type": "command", "command": "locaility hook stop --format claude"}]}),
            ),
        ],
        HookPlatform::Cursor => vec![
            (
                "sessionStart",
                json!({"command": "locaility hook session-start --format cursor", "timeout": 10}),
            ),
            (
                "subagentStart",
                json!({"command": "locaility hook subagent-start --format cursor", "timeout": 5}),
            ),
            (
                "beforeShellExecution",
                json!({"command": "locaility hook pre-tool-use --format cursor", "timeout": 5}),
            ),
            (
                "beforeMCPExecution",
                json!({"command": "locaility hook pre-tool-use --format cursor", "timeout": 5}),
            ),
            (
                "preToolUse",
                json!({"command": "locaility hook pre-tool-use --format cursor", "timeout": 5}),
            ),
            (
                "postToolUse",
                json!({"command": "locaility hook post-tool-use --format cursor", "timeout": 5}),
            ),
            (
                "subagentStop",
                json!({"command": "locaility hook subagent-stop --format cursor", "timeout": 5}),
            ),
            (
                "stop",
                json!({"command": "locaility hook stop --format cursor", "timeout": 5}),
            ),
        ],
        HookPlatform::Gemini => vec![
            (
                "SessionStart",
                json!({
                    "hooks": [{
                        "name": "locaility-session-start",
                        "type": "command",
                        "command": "locaility hook session-start --format gemini",
                        "timeout": 10000
                    }]
                }),
            ),
            (
                "BeforeTool",
                json!({
                    "matcher": "write_file|replace|run_shell_command|mcp_.*|locaility_.*|delegate_to_agent|invoke_subagent|task",
                    "hooks": [{
                        "name": "locaility-before-tool",
                        "type": "command",
                        "command": "locaility hook pre-tool-use --format gemini",
                        "timeout": 5000
                    }]
                }),
            ),
            (
                "AfterTool",
                json!({
                    "matcher": "write_file|replace|run_shell_command|mcp_.*|locaility_.*|delegate_to_agent|invoke_subagent|task",
                    "hooks": [{
                        "name": "locaility-after-tool",
                        "type": "command",
                        "command": "locaility hook post-tool-use --format gemini",
                        "timeout": 5000
                    }]
                }),
            ),
        ],
        HookPlatform::Generic => vec![
            (
                "session-start",
                json!({"managedBy": "locaility", "type": "command", "command": "locaility hook session-start"}),
            ),
            (
                "subagent-start",
                json!({"managedBy": "locaility", "type": "command", "command": "locaility hook subagent-start"}),
            ),
            (
                "pre-invocation",
                json!({"managedBy": "locaility", "type": "command", "command": "locaility hook pre-invocation"}),
            ),
            (
                "pre-tool-use",
                json!({"managedBy": "locaility", "type": "command", "command": "locaility hook pre-tool-use"}),
            ),
            (
                "post-tool-use",
                json!({"managedBy": "locaility", "type": "command", "command": "locaility hook post-tool-use"}),
            ),
            (
                "subagent-stop",
                json!({"managedBy": "locaility", "type": "command", "command": "locaility hook subagent-stop"}),
            ),
            (
                "stop",
                json!({"managedBy": "locaility", "type": "command", "command": "locaility hook stop"}),
            ),
        ],
        HookPlatform::Antigravity => Vec::new(),
    }
}

fn known_events_for_removal(platform: HookPlatform) -> &'static [&'static str] {
    match platform {
        HookPlatform::Claude => &[
            "SessionStart",
            "SubagentStart",
            "UserPromptSubmit",
            "PreToolUse",
            "PostToolUse",
            "SubagentStop",
            "Stop",
        ],
        HookPlatform::Cursor => &[
            "sessionStart",
            "subagentStart",
            "beforeSubmitPrompt",
            "beforeShellExecution",
            "beforeMCPExecution",
            "preToolUse",
            "postToolUse",
            "afterFileEdit",
            "subagentStop",
            "stop",
        ],
        HookPlatform::Gemini => &["SessionStart", "BeforeTool", "AfterTool"],
        HookPlatform::Generic => &[
            "session-start",
            "subagent-start",
            "pre-invocation",
            "pre-tool-use",
            "post-tool-use",
            "subagent-stop",
            "stop",
        ],
        HookPlatform::Antigravity => &[
            "SessionStart",
            "PreInvocation",
            "PreToolUse",
            "PostToolUse",
            "Stop",
        ],
    }
}

fn strip_locaility_from_hooks_map(hooks_map: &mut Map<String, Value>, events: &[&str]) {
    for ev in events {
        if let Some(arr) = hooks_map.get_mut(*ev).and_then(Value::as_array_mut) {
            arr.retain(|item| !is_locaility_hook_entry(item));
        }
        if hooks_map
            .get(*ev)
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
        {
            hooks_map.remove(*ev);
        }
    }
}

/// Apply LocAIlity hook entries to a JSON object without disturbing user hooks.
pub fn apply_hooks_json(existing: Option<&Value>, platform: HookPlatform) -> Value {
    let mut root = existing
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if platform == HookPlatform::Antigravity {
        if let Some(hooks_map) = root.get_mut("hooks").and_then(Value::as_object_mut) {
            strip_locaility_from_hooks_map(hooks_map, known_events_for_removal(platform));
            if hooks_map.is_empty() {
                root.remove("hooks");
            }
        }
        root.insert(AGY_HOOK_GROUP.to_string(), desired_antigravity_group());
        return Value::Object(root);
    }

    if platform == HookPlatform::Cursor || platform == HookPlatform::Generic {
        root.entry("version".to_string())
            .or_insert_with(|| json!(1));
    }
    let hooks_val = root
        .entry("hooks".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !hooks_val.is_object() {
        *hooks_val = Value::Object(Map::new());
    }
    if let Some(hooks_map) = hooks_val.as_object_mut() {
        strip_locaility_from_hooks_map(hooks_map, known_events_for_removal(platform));
        for (ev, entry) in platform_event_entries(platform) {
            let list = hooks_map
                .entry(ev.to_string())
                .or_insert_with(|| Value::Array(Vec::new()));
            if !list.is_array() {
                *list = Value::Array(Vec::new());
            }
            if let Some(arr) = list.as_array_mut() {
                arr.push(entry);
            }
        }
    }
    Value::Object(root)
}

/// Remove only LocAIlity-managed hook entries from a JSON object.
pub fn remove_hooks_json(existing: &Value, platform: HookPlatform) -> Value {
    let Some(mut root) = existing.as_object().cloned() else {
        return existing.clone();
    };
    if platform == HookPlatform::Antigravity {
        root.remove(AGY_HOOK_GROUP);
    }
    if let Some(hooks_map) = root.get_mut("hooks").and_then(Value::as_object_mut) {
        strip_locaility_from_hooks_map(hooks_map, known_events_for_removal(platform));
        if hooks_map.is_empty() {
            root.remove("hooks");
        }
    }
    Value::Object(root)
}
