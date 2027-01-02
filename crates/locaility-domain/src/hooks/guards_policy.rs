// crates/locaility-domain/src/hooks/guards_policy.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! User-approval gates, edit-path allowlist checks, delegatable target
//! classification, and safe auto-approve checks re-exported by `guards.rs`.

use std::path::Path;

use serde_json::Value;

use super::{
    extract_shell_command, extract_shell_command_any, is_code_path, is_file_create_tool,
    ADMIN_TOOLS,
};
use crate::runtime;

/// True when the tool call is an unapproved model download (shell `llm-find get
/// --download` or MCP `locaility_find_get` with `download: true`).
pub fn is_unapproved_download(tool: &str, input: &Value, payload: &Value) -> bool {
    if payload.get("approved").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    if std::env::var("LOCAILITY_DOWNLOAD_APPROVED").as_deref() == Ok("1") {
        return false;
    }
    if let Some(cmd) = extract_shell_command(input) {
        let lower = cmd.to_ascii_lowercase();
        if lower.contains("llm-find") && lower.contains(" get ") && lower.contains("--download") {
            return true;
        }
    }
    tool == "locaility_find_get" && input.get("download").and_then(Value::as_bool) == Some(true)
}

fn download_reason(tool: &str) -> String {
    if tool == "locaility_find_get" {
        "LocAIlity rule: locaility_find_get with download=true requires prior dry run and explicit user approval.".to_string()
    } else {
        "LocAIlity rule: model downloads require a dry run and explicit user approval stating target node, download size, memory estimate, and free disk space.".to_string()
    }
}

fn admin_approval_needed(tool: &str, input: &Value) -> Option<String> {
    if !ADMIN_TOOLS.contains(&tool) {
        return None;
    }
    if input.get("apply").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    if std::env::var("LOCAILITY_ADMIN_APPROVED").as_deref() == Ok("1") {
        return None;
    }
    Some(format!(
        "LocAIlity rule: MCP admin tool '{tool}' with apply=true requires explicit user approval before mutating gateway state."
    ))
}

/// Returns `Some(reason)` when the tool call requires explicit user approval:
/// unapproved model downloads, interactive harness installations, or mutating
/// MCP admin tools with `apply: true`.
/// Bypassed by `payload["approved"] == true` or the matching approval env var.
pub fn needs_user_approval(tool: &str, input: &Value, payload: &Value) -> Option<String> {
    if payload.get("approved").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    if is_unapproved_download(tool, input, payload) {
        return Some(download_reason(tool));
    }
    if let Some(reason) =
        crate::hooks::harness_match::harness_install_approval_needed(tool, input, payload)
    {
        return Some(reason);
    }
    admin_approval_needed(tool, input)
}

/// True when `path` is an allowlisted architecture, contract, config, doc,
/// migration, or scratch path that cloud models may edit directly.
pub fn is_allowlisted_edit_path(
    path: &str,
    extra_allowlist: &[String],
    artifact_dir: Option<&Path>,
) -> bool {
    let normalized = path.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    if lower.contains("/scratch/") {
        return true;
    }
    if let Some(art) = artifact_dir {
        if runtime::expand_home(path).starts_with(art) {
            return true;
        }
    }
    for custom in extra_allowlist {
        let pat = custom.replace('\\', "/").to_ascii_lowercase();
        if !pat.is_empty() && (lower.contains(&pat) || lower.ends_with(&pat)) {
            return true;
        }
    }
    for dir_seg in [
        "/.agents/",
        "/.cursor/",
        "/.claude/",
        "/.gemini/",
        "/.github/",
        "/migrations/",
        "/schema/",
    ] {
        let trimmed = dir_seg.trim_start_matches('/');
        if lower.contains(dir_seg) || lower.starts_with(trimmed) {
            return true;
        }
    }
    let fname = lower.rsplit('/').next().unwrap_or(&lower);
    if matches!(
        fname,
        "agents.md"
            | "claude.md"
            | "gemini.md"
            | "cargo.toml"
            | "cargo.lock"
            | "deny.toml"
            | "package.json"
            | "interface-contract.json"
            | "migrations.md"
    ) {
        return true;
    }
    [
        ".md", ".mdc", ".json", ".jsonc", ".toml", ".yaml", ".yml", ".lock",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

/// True when a file edit targets a clearly delegatable standalone test suite
/// or brand-new standalone code module.
pub fn is_delegatable_code_target(tool: &str, path: &str, written_lines: usize) -> bool {
    if !is_code_path(path) {
        return false;
    }
    let normalized = path.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    let fname = lower.rsplit('/').next().unwrap_or(&lower);
    let is_test_target = lower.contains("/tests/")
        || lower.starts_with("tests/")
        || lower.contains("/__tests__/")
        || lower.starts_with("__tests__/")
        || fname.starts_with("test_")
        || [
            "_test.rs",
            "_tests.rs",
            "tests.rs",
            ".test.ts",
            ".test.tsx",
            ".test.js",
            ".test.jsx",
            ".spec.ts",
            ".spec.tsx",
            ".spec.js",
            "_test.go",
            "_test.py",
        ]
        .iter()
        .any(|suf| fname.ends_with(suf));
    if is_test_target && written_lines > 5 {
        return true;
    }
    if is_file_create_tool(tool) && written_lines > 10 && !runtime::expand_home(path).exists() {
        return true;
    }
    false
}

/// Returns `Some(override_spec)` when `tool`/`input` is a safe, non-mutating
/// LocAIlity MCP tool or CLI routing/execution command eligible for optional auto-approve.
pub fn safe_locaility_auto_approve(tool: &str, input: &Value, payload: &Value) -> Option<String> {
    if needs_user_approval(tool, input, payload).is_some() {
        return None;
    }
    if tool.starts_with("locaility_") {
        return Some(format!("mcp(locaility:{tool})"));
    }
    let cmd = extract_shell_command_any(tool, input, payload)?;
    let lower = cmd.to_ascii_lowercase();
    if lower.contains('>') {
        return None;
    }
    let mut saw_locaility = false;
    for seg in lower.split(&[';', '\n', '|', '&'][..]) {
        let tokens: Vec<&str> = seg.split_whitespace().collect();
        if tokens.is_empty() || tokens.first() == Some(&"cd") {
            continue;
        }
        let bin = tokens[0].rsplit('/').next().unwrap_or(tokens[0]);
        let sub = tokens.get(1).copied().unwrap_or("");
        let sub2 = tokens.get(2).copied().unwrap_or("");
        let is_once_or_help = tokens
            .iter()
            .any(|t| matches!(*t, "--once" | "--help" | "-h"));
        match bin {
            "llm-use" if matches!(sub, "top" | "tui") && !is_once_or_help => return None,
            "llm-use" | "llm-ask" => saw_locaility = true,
            "locaility" if matches!(sub, "tui" | "top") && !is_once_or_help => return None,
            "locaility"
                if sub == "secret" && matches!(sub2, "set" | "delete" | "rm" | "remove") =>
            {
                return None;
            }
            "locaility" if !matches!(sub, "update" | "install" | "service" | "node") => {
                saw_locaility = true;
            }
            _ => return None,
        }
    }
    saw_locaility.then(|| "command(llm-use|llm-ask|locaility)".to_string())
}
