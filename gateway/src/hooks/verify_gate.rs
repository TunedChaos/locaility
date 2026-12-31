// gateway/src/hooks/verify_gate.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `PreToolUse` verification gate for `git push`, `gh pr create`, GitHub MCP
//! PR/push tools, and non-blocking major-code-change reminders.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::runtime;
use crate::setup::enforce::bypass_hooks_env_active;
use crate::verify_receipt::{
    check_repo_verified, check_repo_verified_for_push, classify_verify_command,
    has_code_changes_against_base, recommended_verify_command, resolve_git_toplevel, VerifyTier,
};

use super::adapters::PreToolOutcome;
use super::eval::ExtraSessionFlags;
use super::guards;
use super::shell_split::{bin_stem_eq, split_shell_segments, tokenize_unquoted};
use super::state::{load_store, now_unix, save_store};

pub const RULE_BEFORE_PR: &str = "unverified_code_before_pr";
pub const RULE_MAJOR_CHANGE: &str = "unverified_major_change";
pub const MAJOR_CHANGE_FILES: usize = 3;
pub const MAJOR_CHANGE_LINES: usize = 100;

const ROOT_KEYS: &[&str] = &[
    "cwd",
    "Cwd",
    "workspaceRoot",
    "workspace_root",
    "working_directory",
    "rootPath",
];

fn strip_cmd_prefixes(toks: &[String]) -> &[String] {
    let mut slice = toks;
    while let Some(first) = slice.first() {
        if (first.contains('=') && !first.starts_with('-'))
            || matches!(first.as_str(), "env" | "time" | "nice" | "command")
        {
            slice = &slice[1..];
            continue;
        }
        break;
    }
    slice
}

/// Parse a `git ...` segment, returning `(optional -C dir, subcommand, remaining args)`.
fn parse_git_invocation(toks: &[String]) -> Option<(Option<String>, &str, &[String])> {
    let toks = strip_cmd_prefixes(toks);
    let first = toks.first()?;
    if !bin_stem_eq(first, "git") {
        return None;
    }
    let mut c_dir: Option<String> = None;
    let mut i = 1;
    while i < toks.len() {
        let t = toks[i].as_str();
        if t == "-C" {
            c_dir = toks.get(i + 1).cloned();
            i += 2;
            continue;
        }
        if let Some(rest) = t.strip_prefix("-C") {
            if !rest.is_empty() {
                c_dir = Some(rest.to_string());
                i += 1;
                continue;
            }
        }
        if matches!(
            t,
            "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
        ) {
            i += 2;
            continue;
        }
        if t.starts_with('-') {
            i += 1;
            continue;
        }
        return Some((c_dir, t, &toks[i + 1..]));
    }
    None
}

/// Parse `gh ... pr create ...`, returning `(optional -R/--repo spec, remaining args)`.
fn parse_gh_pr_create(toks: &[String]) -> Option<(Option<String>, Vec<&str>)> {
    let toks = strip_cmd_prefixes(toks);
    let first = toks.first()?;
    if !bin_stem_eq(first, "gh") {
        return None;
    }
    let mut repo_spec: Option<String> = None;
    let mut non_flag_pos = Vec::new();
    let mut flags = Vec::new();
    let mut i = 1;
    while i < toks.len() {
        let t = toks[i].as_str();
        if matches!(t, "-R" | "--repo") {
            repo_spec = toks.get(i + 1).cloned();
            i += 2;
            continue;
        }
        if let Some(val) = t.strip_prefix("--repo=").or_else(|| t.strip_prefix("-R=")) {
            repo_spec = Some(val.to_string());
            i += 1;
            continue;
        }
        if t.starts_with('-') {
            flags.push(t);
            i += 1;
            continue;
        }
        non_flag_pos.push(t);
        i += 1;
    }
    if non_flag_pos.first() == Some(&"pr") && non_flag_pos.get(1) == Some(&"create") {
        return Some((repo_spec, flags));
    }
    None
}

fn root_from_json(val: &Value) -> Option<PathBuf> {
    for key in ROOT_KEYS {
        if let Some(s) = val.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(runtime::expand_home(trimmed));
            }
        }
    }
    None
}

fn initial_base_dir(input: &Value, payload: &Value) -> PathBuf {
    root_from_json(input)
        .or_else(|| root_from_json(payload))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn join_rel(base: &Path, sub: &str) -> PathBuf {
    let p = runtime::expand_home(sub);
    if p.is_absolute() {
        p
    } else {
        base.join(p)
    }
}

fn remote_origin_url(repo_root: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["config", "--get", "remote.origin.url"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn repo_matches_spec(repo_root: &Path, spec: &str) -> bool {
    let clean_spec = spec.trim().trim_end_matches(".git").trim_matches('/');
    let short = clean_spec.rsplit('/').next().unwrap_or(clean_spec);
    if repo_root
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(short))
    {
        return true;
    }
    if let Some(url) = remote_origin_url(repo_root) {
        let lower_u = url.trim_end_matches(".git").to_ascii_lowercase();
        let lower_spec = clean_spec.to_ascii_lowercase();
        let lower_short = short.to_ascii_lowercase();
        if lower_u.ends_with(&format!("/{lower_spec}"))
            || lower_u.ends_with(&format!(":{lower_spec}"))
            || lower_u.ends_with(&format!("/{lower_short}"))
            || lower_u.ends_with(&format!(":{lower_short}"))
        {
            return true;
        }
    }
    false
}

fn resolve_repo_with_spec(base_dir: &Path, spec: Option<&str>) -> Option<PathBuf> {
    let Some(spec) = spec.filter(|s| !s.trim().is_empty()) else {
        return Some(base_dir.to_path_buf());
    };
    if let Some(top) = resolve_git_toplevel(base_dir) {
        if repo_matches_spec(&top, spec) {
            return Some(base_dir.to_path_buf());
        }
        if let Some(parent) = top.parent() {
            let short = spec
                .trim_end_matches(".git")
                .rsplit('/')
                .next()
                .unwrap_or(spec);
            let sibling = parent.join(short);
            if resolve_git_toplevel(&sibling).is_some_and(|t| repo_matches_spec(&t, spec)) {
                return Some(sibling);
            }
        }
        return None;
    }
    let short = spec
        .trim_end_matches(".git")
        .rsplit('/')
        .next()
        .unwrap_or(spec);
    let child = base_dir.join(short);
    if resolve_git_toplevel(&child).is_some_and(|t| repo_matches_spec(&t, spec)) {
        return Some(child);
    }
    None
}

fn is_mcp_pr_or_push_tool(tool: &str) -> bool {
    let lower = tool.to_ascii_lowercase();
    lower == "create_pull_request"
        || lower == "push_files"
        || lower.ends_with("_create_pull_request")
        || lower.ends_with("__create_pull_request")
        || lower.ends_with("_push_files")
        || lower.ends_with("__push_files")
}

/// Detect `git push`, `gh pr create`, or GitHub MCP `create_pull_request` /
/// `push_files`, returning the target local directory to verify.
pub fn detect_push_or_pr_repo(tool: &str, input: &Value, payload: &Value) -> Option<PathBuf> {
    if is_mcp_pr_or_push_tool(tool) {
        let dir = initial_base_dir(input, payload);
        let spec = match (
            input.get("owner").and_then(Value::as_str),
            input.get("repo").and_then(Value::as_str),
        ) {
            (Some(o), Some(r)) if !o.is_empty() && !r.contains('/') => Some(format!("{o}/{r}")),
            (_, Some(r)) => Some(r.to_string()),
            _ => None,
        };
        return resolve_repo_with_spec(&dir, spec.as_deref());
    }

    let cmd = guards::extract_shell_command_any(tool, input, payload)?;
    let mut cur_dir = initial_base_dir(input, payload);
    for seg in split_shell_segments(cmd) {
        let toks = tokenize_unquoted(seg);
        if toks.is_empty() {
            continue;
        }
        if toks[0] == "cd" {
            let target = if toks.get(1).map(String::as_str) == Some("--") {
                toks.get(2)
            } else {
                toks.get(1)
            };
            if let Some(d) = target {
                cur_dir = join_rel(&cur_dir, d);
            }
            continue;
        }
        if let Some((git_c, sub, rest)) = parse_git_invocation(&toks) {
            if sub == "push"
                && !rest
                    .iter()
                    .any(|t| matches!(t.as_str(), "--help" | "-h" | "--dry-run" | "-n"))
            {
                let eff = match git_c {
                    Some(c) => join_rel(&cur_dir, &c),
                    None => cur_dir,
                };
                return Some(eff);
            }
        }
        if let Some((repo_spec, flags)) = parse_gh_pr_create(&toks) {
            if !flags.iter().any(|t| matches!(*t, "--help" | "-h")) {
                return resolve_repo_with_spec(&cur_dir, repo_spec.as_deref());
            }
        }
    }
    None
}

/// Detect `git commit` (excluding `--help` / `--dry-run`), returning the target directory.
pub fn detect_git_commit_repo(cmd: &str, payload: &Value) -> Option<PathBuf> {
    let mut cur_dir = initial_base_dir(&Value::Null, payload);
    for seg in split_shell_segments(cmd) {
        let toks = tokenize_unquoted(seg);
        if toks.is_empty() {
            continue;
        }
        if toks[0] == "cd" {
            let target = if toks.get(1).map(String::as_str) == Some("--") {
                toks.get(2)
            } else {
                toks.get(1)
            };
            if let Some(d) = target {
                cur_dir = join_rel(&cur_dir, d);
            }
            continue;
        }
        if let Some((git_c, sub, rest)) = parse_git_invocation(&toks) {
            if sub == "commit"
                && !rest
                    .iter()
                    .any(|t| matches!(t.as_str(), "--help" | "-h" | "--dry-run" | "--porcelain"))
            {
                let eff = match git_c {
                    Some(c) => join_rel(&cur_dir, &c),
                    None => cur_dir,
                };
                return Some(eff);
            }
        }
    }
    None
}

/// True when a call executes a compile/test run via `llm-use run` or `locaility_run`.
pub fn is_verify_run_invocation(tool: &str, input: &Value, payload: &Value) -> bool {
    if tool == "locaility_run" {
        if let Some(arr) = input.get("command").and_then(Value::as_array) {
            let cmd: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            let cwd = initial_base_dir(input, payload);
            return classify_verify_command(&cmd, &cwd).is_some();
        }
    }
    let Some(cmd) = guards::extract_shell_command_any(tool, input, payload) else {
        return false;
    };
    for seg in split_shell_segments(cmd) {
        let toks = tokenize_unquoted(seg);
        let Some(pos) = toks.iter().position(|t| bin_stem_eq(t, "llm-use")) else {
            continue;
        };
        if toks.get(pos + 1).map(String::as_str) != Some("run") {
            continue;
        }
        let child_start = toks[pos + 2..]
            .iter()
            .position(|t| t == "--")
            .map(|idx| pos + 2 + idx + 1)
            .unwrap_or(pos + 2);
        let child = &toks[child_start..];
        if classify_verify_command(child, &initial_base_dir(input, payload)).is_some()
            || crate::verify_receipt::classify_shell_str(&child.join(" "), false).is_some()
        {
            return true;
        }
    }
    false
}

/// Update dirty code file/line counters on `PostToolUse`. Returns `true` if state changed.
pub fn update_post_tool_verify_state(
    tool: &str,
    input: &Value,
    payload: &Value,
    artifact_dir: Option<&Path>,
    dirty_files: &mut Vec<String>,
    dirty_lines: &mut usize,
    reminded: &mut bool,
) -> bool {
    if is_verify_run_invocation(tool, input, payload) {
        let had = !dirty_files.is_empty() || *dirty_lines > 0 || *reminded;
        dirty_files.clear();
        *dirty_lines = 0;
        *reminded = false;
        return had;
    }
    if !guards::is_file_edit_tool(tool) {
        return false;
    }
    let Some(path) = guards::edit_file_path(input) else {
        return false;
    };
    if !guards::is_code_path(path) {
        return false;
    }
    let norm = path.replace('\\', "/");
    if norm.contains("/scratch/") {
        return false;
    }
    if let Some(art) = artifact_dir {
        if runtime::expand_home(path).starts_with(art) {
            return false;
        }
    }
    if !dirty_files.iter().any(|p| p == path) {
        dirty_files.push(path.to_string());
    }
    *dirty_lines = dirty_lines.saturating_add(guards::count_written_lines(input).max(1));
    true
}

/// Step 1 hard gate on `git push`, `gh pr create`, and GitHub MCP PR/push tools.
pub fn check_pre_tool_push_or_pr_gate(
    tool: &str,
    input: &Value,
    payload: &Value,
    state_dir: &Path,
    warn_only: bool,
) -> Option<PreToolOutcome> {
    if bypass_hooks_env_active() {
        return None;
    }
    let dir = detect_push_or_pr_repo(tool, input, payload)?;
    let repo_root = resolve_git_toplevel(&dir)?;
    if !has_code_changes_against_base(&repo_root, None) {
        return None;
    }
    let Err(detail) =
        check_repo_verified_for_push(state_dir, &repo_root, VerifyTier::FullPreflight)
    else {
        return None;
    };
    let reason = format!("LocAIlity rule: {detail}");
    Some(if warn_only {
        PreToolOutcome::Warn {
            rule: RULE_BEFORE_PR.to_string(),
            reason,
        }
    } else {
        PreToolOutcome::Deny {
            rule: RULE_BEFORE_PR.to_string(),
            reason,
        }
    })
}

/// Non-blocking reminder on `git commit` or after `3+` code files / `100+` lines edited,
/// evaluated ONLY after all `Deny` / `Ask` / `AutoApprove` checks pass, and only on
/// file-edit or shell-command calls (never on read-only tools like `read_file`).
pub(crate) fn eval_pre_tool_major_change_reminder(
    tool: &str,
    input: &Value,
    payload: &Value,
    state_dir: &Path,
    sid: &str,
    extra: ExtraSessionFlags,
) -> Option<PreToolOutcome> {
    if bypass_hooks_env_active() || is_verify_run_invocation(tool, input, payload) {
        return None;
    }
    let cmd_opt = guards::extract_shell_command_any(tool, input, payload);
    if !guards::is_file_edit_tool(tool) && cmd_opt.is_none() {
        return None;
    }

    if let Some(cmd) = cmd_opt {
        if let Some(dir) = detect_git_commit_repo(cmd, payload) {
            if let Some(repo_root) = resolve_git_toplevel(&dir) {
                if has_code_changes_against_base(&repo_root, Some("HEAD"))
                    && check_repo_verified(state_dir, &repo_root, VerifyTier::Incremental).is_err()
                {
                    let rem = recommended_verify_command(&repo_root);
                    let reason = format!(
                        "LocAIlity reminder: committing code changes without a fresh local compile/test verification receipt. Run incremental compile + tests via 'llm-use run --errors-only -- {rem}' after each major code change."
                    );
                    eprintln!("locaility hook [warn:{RULE_MAJOR_CHANGE}]: {reason}");
                    return Some(PreToolOutcome::Warn {
                        rule: RULE_MAJOR_CHANGE.to_string(),
                        reason,
                    });
                }
            }
        }
    }

    let mut store = load_store(state_dir);
    let sess = store.sessions.get(sid).cloned().unwrap_or_default();
    let d_files = sess.dirty_code_files.len().max(extra.dirty_code_files);
    let d_lines = sess.dirty_code_lines.max(extra.dirty_code_lines);
    let reminded = sess.reminded_major_change || extra.reminded_major_change;
    if !reminded && (d_files >= MAJOR_CHANGE_FILES || d_lines >= MAJOR_CHANGE_LINES) {
        let reason = format!(
            "LocAIlity reminder: {d_files} code file(s) ({d_lines} lines) edited since the last local compile/test check. Run incremental compile + tests via 'llm-use run --errors-only -- <cmd>' (cleanly unloading idle local models first) after each major code change."
        );
        eprintln!("locaility hook [warn:{RULE_MAJOR_CHANGE}]: {reason}");
        let entry = store.sessions.entry(sid.to_string()).or_default();
        entry.reminded_major_change = true;
        entry.updated_at = now_unix();
        save_store(state_dir, &mut store);
        return Some(PreToolOutcome::Warn {
            rule: RULE_MAJOR_CHANGE.to_string(),
            reason,
        });
    }
    None
}

#[cfg(test)]
#[path = "verify_gate_tests.rs"]
mod tests;
