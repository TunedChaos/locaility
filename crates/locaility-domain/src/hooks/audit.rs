// crates/locaility-domain/src/hooks/audit.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only self-audit of Antigravity, Claude Code, and Cursor hook and MCP
//! configuration files (`locaility hooks check` and `locaility doctor`).

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::doctor::Check;

pub const RELOAD_TRUST_REMINDER: &str =
    "After updating hooks or MCP configs, verify Antigravity Workspace Trust and reload the active window/session so changes take effect.";

const AGY_RETIRED_TOOLS: [&str; 4] = [
    "view_file",
    "write_to_file",
    "replace_file_content",
    "multi_replace_file_content",
];

#[derive(Debug, Clone, Serialize)]
pub struct HookAuditFinding {
    pub code: String,
    pub platform: String,
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct HooksMcpAuditReport {
    pub ok: bool,
    pub findings: Vec<HookAuditFinding>,
    pub reload_reminder: &'static str,
}

/// Audit hook and MCP configs under `home` and optional `project` (strictly read-only).
pub fn audit_hooks_and_mcp(
    home: &Path,
    project: Option<&Path>,
    cursor_cli_present: bool,
) -> HooksMcpAuditReport {
    let mut findings = Vec::new();
    audit_antigravity_hooks(home, project, &mut findings);
    audit_antigravity_mcp(home, &mut findings);
    audit_claude_mcp(home, project, &mut findings);
    audit_cursor_hooks(project, cursor_cli_present, &mut findings);
    HooksMcpAuditReport {
        ok: findings.is_empty(),
        findings,
        reload_reminder: RELOAD_TRUST_REMINDER,
    }
}

/// Surface `hooks_and_mcp` in `locaility doctor` whenever `config.json` exists
/// (preserving baseline 8-check output on unconfigured state directories).
pub fn doctor_check(state_dir: &Path) -> Option<Check> {
    if !state_dir.join("config.json").is_file() {
        return None;
    }
    let home = crate::runtime::expand_home("~");
    let cursor_cli = crate::runtime::which("cursor-agent").is_some()
        || crate::runtime::which("cursor").is_some();
    let report = audit_hooks_and_mcp(&home, None, cursor_cli);
    if report.ok {
        return Some(Check {
            id: "hooks_and_mcp",
            status: "ok",
            detail: "hook adapters and MCP visibility configs audited cleanly".to_string(),
        });
    }
    let preview: Vec<String> = report
        .findings
        .iter()
        .take(3)
        .map(|f| format!("{}:{}", f.platform, f.code))
        .collect();
    Some(Check {
        id: "hooks_and_mcp",
        status: "warn",
        detail: format!(
            "{} hook/MCP warning(s) ({}); run: locaility hooks check",
            report.findings.len(),
            preview.join(", ")
        ),
    })
}

fn audit_antigravity_hooks(home: &Path, project: Option<&Path>, out: &mut Vec<HookAuditFinding>) {
    let mut candidates = vec![
        home.join(".gemini").join("config").join("hooks.json"),
        home.join(".gemini")
            .join("config")
            .join("plugins")
            .join("locaility")
            .join("hooks.json"),
    ];
    if let Some(p) = project {
        candidates.push(p.join(".agents").join("hooks.json"));
    }
    for path in candidates {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let shown = path.display().to_string();
        for tool in AGY_RETIRED_TOOLS {
            if text.contains(tool) {
                out.push(finding(
                    "agy_retired_tool_matcher",
                    "antigravity",
                    &shown,
                    format!(
                        "{shown} references retired Antigravity tool '{tool}'; replace with current matchers (run_command, write_file, edit_file, read_file, call_mcp_tool|mcp_.*)"
                    ),
                ));
                break;
            }
        }
        if text.contains("PreInvocation") && text.contains("locaility hook pre-invocation") {
            out.push(finding(
                "agy_pre_invocation_bloat",
                "antigravity",
                &shown,
                format!(
                    "{shown} wires PreInvocation 'locaility hook pre-invocation'; prefer one-time SessionStart context to avoid conversation trajectory bloat"
                ),
            ));
        }
        let has_tool_hook = text.contains("PreToolUse") || text.contains("PostToolUse");
        if has_tool_hook && text.contains("locaility hook ") && !text.contains("mcp_.*") {
            out.push(finding(
                "agy_missing_mcp_matcher",
                "antigravity",
                &shown,
                format!(
                    "{shown} lacks 'mcp_.*' in PreToolUse/PostToolUse matchers, so eager mcp_locaility_* tool calls bypass hook tracking"
                ),
            ));
        }
        if has_tool_hook && text.contains("locaility hook ") && !text.contains("invoke_subagent") {
            out.push(finding(
                "agy_missing_subagent_matcher",
                "antigravity",
                &shown,
                format!(
                    "{shown} lacks 'invoke_subagent' in PreToolUse/PostToolUse matchers, so subagent spawns bypass LocAIlity local-first enforcement; run: locaility hooks install --platform antigravity"
                ),
            ));
        }
    }
}

fn audit_antigravity_mcp(home: &Path, out: &mut Vec<HookAuditFinding>) {
    let cfg_dir = home.join(".gemini").join("config");
    if !cfg_dir.is_dir() {
        return;
    }
    let candidates = [
        cfg_dir.join("mcp_config.json"),
        cfg_dir
            .join("plugins")
            .join("locaility")
            .join("mcp_config.json"),
    ];
    let mut found: Vec<(PathBuf, Value)> = Vec::new();
    for path in candidates {
        let Some(doc) = read_json(&path) else {
            continue;
        };
        if let Some(entry) = doc.pointer("/mcpServers/locaility") {
            found.push((path, entry.clone()));
        }
    }
    if found.is_empty() {
        let default_mcp = cfg_dir.join("mcp_config.json");
        out.push(finding(
            "agy_mcp_missing",
            "antigravity",
            &default_mcp.display().to_string(),
            "mcpServers.locaility is not registered for Antigravity; run: locaility harness mcp install --platform antigravity",
        ));
        return;
    }
    if found
        .iter()
        .any(|(_, entry)| entry.get("eager").and_then(Value::as_bool) == Some(true))
    {
        return;
    }
    if let Some((path, _)) = found.first() {
        out.push(finding(
            "agy_mcp_missing_eager",
            "antigravity",
            &path.display().to_string(),
            "mcpServers.locaility is missing '\"eager\": true', hiding tools behind lazy call_mcp_tool; run: locaility harness mcp install --platform antigravity",
        ));
    }
}

fn audit_claude_mcp(home: &Path, project: Option<&Path>, out: &mut Vec<HookAuditFinding>) {
    let user_json = home.join(".claude.json");
    let proj_json = project.map(|p| p.join(".mcp.json"));
    if !home.join(".claude").is_dir()
        && !user_json.is_file()
        && !proj_json.as_ref().is_some_and(|p| p.is_file())
    {
        return;
    }
    for path in [user_json].into_iter().chain(proj_json) {
        let Some(doc) = read_json(&path) else {
            continue;
        };
        let Some(entry) = doc.pointer("/mcpServers/locaility") else {
            continue;
        };
        if entry.get("alwaysLoad").and_then(Value::as_bool) != Some(true) {
            out.push(finding(
                "claude_mcp_missing_always_load",
                "claude",
                &path.display().to_string(),
                "mcpServers.locaility is missing '\"alwaysLoad\": true'; run: locaility harness mcp install --platform claude",
            ));
        }
    }
}

fn audit_cursor_hooks(
    project: Option<&Path>,
    cursor_cli_present: bool,
    out: &mut Vec<HookAuditFinding>,
) {
    let Some(dir) = project else {
        return;
    };
    if !dir.join(".cursor").is_dir() && !cursor_cli_present {
        return;
    }
    let hooks = dir.join(".cursor").join("hooks.json");
    if hooks.is_file() {
        return;
    }
    out.push(finding(
        "cursor_missing_project_hooks",
        "cursor",
        &hooks.display().to_string(),
        format!(
            "missing project-level {} required by Cursor CLI; run: locaility hooks install --platform cursor --project {}",
            hooks.display(),
            dir.display()
        ),
    ));
}

fn finding(code: &str, platform: &str, path: &str, message: impl Into<String>) -> HookAuditFinding {
    HookAuditFinding {
        code: code.to_string(),
        platform: platform.to_string(),
        path: path.to_string(),
        message: message.into(),
    }
}

fn read_json(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}
