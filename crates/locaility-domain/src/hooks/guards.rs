// crates/locaility-domain/src/hooks/guards.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared `PreToolUse` guard checks reused by the default evaluator (`eval.rs`)
//! and the strict Antigravity protojson evaluator (`antigravity.rs`), so both
//! hook formats enforce identical rules with zero duplication.
//!
//! Every check is deterministic and side-effect free. Callers decide how to map
//! a detection into their platform-specific response shape.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::runtime;

/// Paths that hooks must never write to or mutate through shell commands.
pub const PROTECTED_PATHS: &[&str] = &[
    "~/.grok/AGENTS.md",
    "~/.gemini/GEMINI.md",
    "~/Projects/TunedChaos/Local-AI",
];

/// Shell verbs that mutate files and trigger the protected-path check. `sed` is
/// handled separately because only `sed -i` mutates.
const MUTATING_SHELL_VERBS: &[&str] = &["tee", "mv", "cp", "rm", "install", "chmod", "truncate"];

/// Read-only or harness verbs that never trigger the protected-path check.
const BENIGN_SHELL_VERBS: &[&str] = &["grep", "rg", "echo", "opencode", "llm-ask"];

/// MCP admin tools that mutate gateway state and require explicit user approval
/// when called with `apply: true`.
pub(super) const ADMIN_TOOLS: &[&str] = &[
    "locaility_config",
    "locaility_service",
    "locaility_node",
    "locaility_rules",
    "locaility_find_manage",
    "locaility_telemetry",
];

/// File extensions treated as code for the large-direct-edit guard.
const CODE_EXTENSIONS: &[&str] = &[
    ".rs", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".py", ".go", ".java", ".c", ".cc",
    ".cpp", ".cxx", ".h", ".hpp", ".cs", ".rb", ".swift", ".kt", ".kts", ".scala", ".zig",
    ".svelte", ".vue", ".php", ".sh", ".bash", ".zsh", ".fish", ".sql", ".dart", ".lua",
];

// ---------------------------------------------------------------------------
// Tool and input extraction helpers (shared by both evaluators).
// ---------------------------------------------------------------------------

/// Normalize MCP client tool prefixes (`mcp_locaility_*` in Antigravity eager mode
/// and `mcp__locaility__*` in Claude Code / Cursor) to canonical `locaility_*` names.
pub fn normalize_mcp_tool_name(tool: &str) -> &str {
    if let Some(rest) = tool.strip_prefix("mcp__locaility__") {
        if rest.starts_with("locaility_") {
            return rest;
        }
    }
    if let Some(rest) = tool.strip_prefix("mcp_locaility__") {
        if rest.starts_with("locaility_") {
            return rest;
        }
    }
    if let Some(rest) = tool.strip_prefix("mcp_locaility_") {
        if rest.starts_with("locaility_") {
            return rest;
        }
        return &tool[4..];
    }
    tool
}

/// Unwrap lazy MCP wrapper calls (`call_mcp_tool` with `ToolName` + `Arguments`)
/// and normalize eager/namespaced MCP tool names so guard checks apply uniformly.
pub fn unwrap_mcp_call<'a>(tool: &'a str, input: &'a Value) -> (&'a str, &'a Value) {
    if tool == "call_mcp_tool" {
        if let Some(inner_tool) = input
            .get("ToolName")
            .or_else(|| input.get("tool_name"))
            .and_then(Value::as_str)
        {
            let inner_args = input
                .get("Arguments")
                .or_else(|| input.get("arguments"))
                .unwrap_or(input);
            return (normalize_mcp_tool_name(inner_tool), inner_args);
        }
    }
    (normalize_mcp_tool_name(tool), input)
}

pub fn is_file_edit_tool(tool_name: &str) -> bool {
    matches!(
        tool_name.to_ascii_lowercase().as_str(),
        "write_file"
            | "edit_file"
            | "replace"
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

pub fn is_file_create_tool(tool_name: &str) -> bool {
    matches!(
        tool_name.to_ascii_lowercase().as_str(),
        "write_file" | "write" | "write_to_file" | "create_file"
    )
}

pub fn edit_file_path(input: &Value) -> Option<&str> {
    input
        .get("path")
        .or_else(|| input.get("Path"))
        .or_else(|| input.get("file_path"))
        .or_else(|| input.get("TargetFile"))
        .and_then(Value::as_str)
}

pub fn extract_shell_command(input: &Value) -> Option<&str> {
    input
        .get("command")
        .or_else(|| input.get("CommandLine"))
        .or_else(|| input.get("cmd"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Extract a shell command from either `tool_input` or top-level `payload`
/// (used by Cursor `beforeShellExecution`, which puts `command` at top level).
pub fn extract_shell_command_any<'a>(
    tool: &str,
    input: &'a Value,
    payload: &'a Value,
) -> Option<&'a str> {
    if let Some(c) = extract_shell_command(input) {
        return Some(c);
    }
    let hook_ev = payload
        .get("hook_event_name")
        .or_else(|| payload.get("hookEventName"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if tool.is_empty() || hook_ev.eq_ignore_ascii_case("beforeShellExecution") {
        return extract_shell_command(payload);
    }
    None
}

pub fn is_code_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    CODE_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

/// First content-bearing string in a file-write payload, if any.
pub fn written_content(input: &Value) -> Option<&str> {
    for key in [
        "content",
        "Content",
        "new_string",
        "Replacement",
        "ReplacementContent",
        "CodeContent",
    ] {
        if let Some(s) = input.get(key).and_then(Value::as_str) {
            return Some(s);
        }
    }
    for key in ["edits", "Edits", "ReplacementChunks"] {
        let Some(arr) = input.get(key).and_then(Value::as_array) else {
            continue;
        };
        for item in arr {
            for k in [
                "Replacement",
                "replacement",
                "new_string",
                "ReplacementContent",
            ] {
                if let Some(s) = item.get(k).and_then(Value::as_str) {
                    return Some(s);
                }
            }
        }
    }
    None
}

/// Total lines written by a file-edit payload (single string or summed edits).
pub fn count_written_lines(input: &Value) -> usize {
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
        let Some(arr) = input.get(key).and_then(Value::as_array) else {
            continue;
        };
        return arr
            .iter()
            .map(|item| {
                [
                    "Replacement",
                    "replacement",
                    "new_string",
                    "ReplacementContent",
                ]
                .iter()
                .filter_map(|k| item.get(*k).and_then(Value::as_str))
                .next()
                .map(|s| s.lines().count())
                .unwrap_or(0)
            })
            .sum();
    }
    0
}

// ---------------------------------------------------------------------------
// Guard predicates.
// ---------------------------------------------------------------------------

/// True when a shell command launches a model server directly instead of going
/// through `llm-use` or the gateway.
pub fn is_direct_model_server_cmd(cmd: &str) -> bool {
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

/// True when a shell command is a CI polling loop. Event-driven waits
/// (`gh run watch`, webhooks, `llm-use wait`) are allowed.
pub fn is_ci_polling_loop(cmd: &str) -> bool {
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

/// True when a shell command invokes `locaility update --help` / `-h`, which
/// should be redirected to `locaility update-check`.
pub fn is_locaility_update_help_cmd(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    for seg in lower.split(&[';', '\n', '|', '&'][..]) {
        let tokens: Vec<&str> = seg.split_whitespace().collect();
        let Some(pos) = tokens.iter().position(|t| *t == "locaility") else {
            continue;
        };
        if tokens.get(pos + 1) != Some(&"update") {
            continue;
        }
        if tokens[pos + 2..]
            .iter()
            .any(|t| *t == "--help" || *t == "-h")
        {
            return true;
        }
    }
    false
}

fn protected_paths_expanded() -> Vec<PathBuf> {
    PROTECTED_PATHS
        .iter()
        .map(|p| runtime::expand_home(p))
        .collect()
}

fn path_is_protected(path: &Path) -> bool {
    protected_paths_expanded()
        .iter()
        .any(|p| path == p || path.starts_with(p))
}

fn references_protected_path(cmd: &str) -> Option<String> {
    for p in PROTECTED_PATHS {
        if cmd.contains(p) {
            return Some((*p).to_string());
        }
    }
    for p in protected_paths_expanded() {
        let s = p.to_string_lossy().to_string();
        if cmd.contains(&s) {
            return Some(s);
        }
    }
    None
}

fn has_mutation_operator(lower: &str) -> bool {
    if lower.contains('>') {
        return true;
    }
    if lower.contains("sed -i") || lower.contains("sed --in-place") {
        return true;
    }
    MUTATING_SHELL_VERBS
        .iter()
        .any(|v| lower.contains(&format!(" {v} ")) || lower.starts_with(&format!("{v} ")))
}

/// Deny a file-write tool targeting a protected path.
pub fn protected_path_write(tool: &str, input: &Value) -> Option<String> {
    if !is_file_edit_tool(tool) {
        return None;
    }
    let raw = edit_file_path(input)?;
    let expanded = runtime::expand_home(raw);
    if !path_is_protected(&expanded) {
        return None;
    }
    Some(format!(
        "LocAIlity rule: '{raw}' is a protected path; hooks must not write to it."
    ))
}

/// Deny a mutating shell command that touches a protected path, skipping benign
/// read-only or harness verbs.
pub fn protected_path_shell(cmd: &str) -> Option<String> {
    let lower = cmd.to_ascii_lowercase();
    let first = lower.split_whitespace().next().unwrap_or("");
    if BENIGN_SHELL_VERBS.contains(&first) {
        return None;
    }
    if !has_mutation_operator(&lower) {
        return None;
    }
    let matched = references_protected_path(cmd)?;
    Some(format!(
        "LocAIlity rule: shell command mutates protected path '{matched}'; blocked."
    ))
}

fn is_python_shebang(content: &str) -> bool {
    let first_line = content.trim_start().lines().next().unwrap_or("");
    first_line.starts_with("#!") && first_line.to_ascii_lowercase().contains("python")
}

const FORBIDDEN_RUST_CORE_SCRIPT_EXTS: &[&str] = &[
    "py", "sh", "bash", "zsh", "fish", "ps1", "bat", "cmd", "rb", "js", "mjs", "cjs", "ts",
];

fn has_any_shebang(content: &str) -> bool {
    content
        .trim_start_matches(['\u{feff}', ' ', '\t'])
        .starts_with("#!")
}

fn find_repo_language_root(start: &Path) -> Option<(PathBuf, bool)> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        if dir.join("crates/xtask/Cargo.toml").exists() {
            return Some((dir.to_path_buf(), true));
        }
        if dir.join("scripts/check-no-python.sh").exists() {
            return Some((dir.to_path_buf(), false));
        }
        cur = dir.parent();
    }
    None
}

fn payload_workspace_root(payload: &Value) -> Option<PathBuf> {
    for key in [
        "cwd",
        "Cwd",
        "workspaceRoot",
        "workspace_root",
        "working_directory",
        "rootPath",
    ] {
        if let Some(raw) = payload.get(key).and_then(Value::as_str) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(runtime::expand_home(trimmed));
            }
        }
    }
    None
}

fn normalize_lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Deny writing Python files/shebangs in zero-Python repositories, and deny
/// non-Rust scripts or JS/TS files outside `dashboard/**` and
/// `scripts/install.{sh,ps1}` in strict Rust-only `xtask` workspaces.
pub fn zero_python_repo_write(tool: &str, input: &Value, payload: &Value) -> Option<String> {
    if !is_file_edit_tool(tool) {
        return None;
    }
    let raw_path = edit_file_path(input)?;
    let expanded_raw = runtime::expand_home(raw_path);
    let anchored = if expanded_raw.is_absolute() {
        expanded_raw
    } else if let Some(ws) = payload_workspace_root(payload) {
        ws.join(expanded_raw)
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(expanded_raw)
    } else {
        expanded_raw
    };
    let expanded = normalize_lexical(&anchored);
    let start_dir = expanded
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(&expanded);
    let (repo_root, strict_rust_only) = find_repo_language_root(start_dir)?;
    let repo_root = normalize_lexical(&repo_root);

    let lower_path = expanded.to_string_lossy().to_ascii_lowercase();
    let is_py_path = lower_path.ends_with(".py");
    let content_opt = written_content(input);
    let is_py_shebang = content_opt.is_some_and(is_python_shebang);
    if is_py_path || is_py_shebang {
        return Some(
            "LocAIlity rule: this repository enforces zero Python (cargo xtask check-repo); do not create or edit *.py files or Python shebang scripts."
                .to_string(),
        );
    }
    if !strict_rust_only {
        return None;
    }
    let rel = expanded
        .strip_prefix(&repo_root)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    if rel.starts_with("dashboard/")
        || matches!(rel.as_str(), "scripts/install.sh" | "scripts/install.ps1")
    {
        return None;
    }
    let ext = Path::new(&lower_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    if FORBIDDEN_RUST_CORE_SCRIPT_EXTS.contains(&ext) || content_opt.is_some_and(has_any_shebang) {
        return Some(
            "LocAIlity rule: this repository enforces strict Rust-only core (cargo xtask check-repo); non-Rust scripts and JS/TS files are allowed only under dashboard/ and scripts/install.{sh,ps1}."
                .to_string(),
        );
    }
    None
}

#[path = "guards_heavy.rs"]
mod guards_heavy;
pub use guards_heavy::unwrapped_heavy_shell_cmd;

#[path = "guards_policy.rs"]
mod guards_policy;
pub use guards_policy::*;
