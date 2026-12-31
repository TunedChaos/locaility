// gateway/src/hooks/guards.rs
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
const ADMIN_TOOLS: &[&str] = &[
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

fn expand_parent(raw: &str) -> PathBuf {
    let expanded = runtime::expand_home(raw);
    expanded
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| expanded.clone())
}

fn in_zero_python_repo(start: &Path) -> bool {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        if dir.join("scripts/check-no-python.sh").exists() {
            return true;
        }
        cur = dir.parent();
    }
    false
}

/// Deny writing a `*.py` file or a Python shebang script inside a repository
/// that enforces the zero-Python policy (marked by `scripts/check-no-python.sh`).
pub fn zero_python_repo_write(tool: &str, input: &Value) -> Option<String> {
    if !is_file_edit_tool(tool) {
        return None;
    }
    let raw_path = edit_file_path(input);
    let is_py_path = raw_path
        .map(|p| p.to_ascii_lowercase().ends_with(".py"))
        .unwrap_or(false);
    let is_py_shebang = written_content(input)
        .map(is_python_shebang)
        .unwrap_or(false);
    if !is_py_path && !is_py_shebang {
        return None;
    }
    let start_dir = raw_path.map(expand_parent)?;
    if !in_zero_python_repo(&start_dir) {
        return None;
    }
    Some(
        "LocAIlity rule: this repository enforces zero Python (scripts/check-no-python.sh); do not create or edit *.py files or Python shebang scripts."
            .to_string(),
    )
}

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
        super::harness_match::harness_install_approval_needed(tool, input, payload)
    {
        return Some(reason);
    }
    admin_approval_needed(tool, input)
}

fn strip_shell_prefixes<'a>(mut tokens: &'a [&'a str]) -> &'a [&'a str] {
    while let Some(&first) = tokens.first() {
        if first.contains('=') && !first.starts_with('-') {
            tokens = &tokens[1..];
            continue;
        }
        if matches!(first, "time" | "nice" | "env") {
            tokens = &tokens[1..];
            continue;
        }
        break;
    }
    tokens
}

fn is_heavy_segment(tokens: &[&str]) -> bool {
    let tokens = strip_shell_prefixes(tokens);
    let Some(&bin_raw) = tokens.first() else {
        return false;
    };
    if tokens
        .iter()
        .any(|t| matches!(*t, "--help" | "-h" | "--version" | "-V" | "--list"))
    {
        return false;
    }
    let bin = bin_raw.rsplit('/').next().unwrap_or(bin_raw);
    let sub = tokens.get(1).copied().unwrap_or("");
    let sub2 = tokens.get(2).copied().unwrap_or("");
    match bin {
        "cargo" => matches!(
            sub,
            "test" | "clippy" | "build" | "check" | "bench" | "nextest"
        ),
        "npm" | "pnpm" | "yarn" | "bun" => {
            matches!(sub, "test" | "build" | "lint" | "check" | "typecheck")
                || (sub == "run"
                    && matches!(
                        sub2,
                        "test" | "build" | "lint" | "check" | "typecheck" | "verify"
                    ))
        }
        "node" => tokens.contains(&"--test"),
        "release-preflight.sh" | "run-dashboard-playwright.sh" => true,
        "sh" | "bash" => tokens.iter().skip(1).any(|t| {
            let b = t.rsplit('/').next().unwrap_or(t);
            matches!(b, "release-preflight.sh" | "run-dashboard-playwright.sh")
        }),
        "pytest" => true,
        "python" | "python3" => sub == "-m" && sub2 == "pytest",
        "uv" => sub == "run" && sub2 == "pytest",
        "go" => matches!(sub, "test" | "build"),
        "golangci-lint" => sub == "run",
        "mvn" => matches!(sub, "test" | "package" | "verify"),
        "gradle" | "gradlew" => matches!(sub, "test" | "build" | "check"),
        _ => false,
    }
}

/// Detect raw verbose test/build/lint commands that should be wrapped in
/// `llm-use run --errors-only -- <cmd>` (or MCP `locaility_run`).
pub fn unwrapped_heavy_shell_cmd(cmd: &str) -> Option<String> {
    if std::env::var("LOCAILITY_IN_RUN").as_deref() == Ok("1") {
        return None;
    }
    let lower = cmd.to_ascii_lowercase();
    if lower.contains("llm-use run") {
        return None;
    }
    for seg in super::shell_split::split_shell_segments(cmd) {
        let lower_seg = seg.to_ascii_lowercase();
        let tokens: Vec<&str> = lower_seg.split_whitespace().collect();
        if tokens.is_empty() || tokens.first() == Some(&"cd") {
            continue;
        }
        if is_heavy_segment(&tokens) {
            return Some(format!(
                "LocAIlity rule: wrap verbose test/build/lint commands in llm-use so local models unload cleanly and only error slices return. Run instead: llm-use run --errors-only -- {}",
                cmd.trim()
            ));
        }
    }
    None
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
