// crates/locaility-domain/src/hooks/verify_gate_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and cross-platform regression tests for `hooks::verify_gate`.

use super::*;
use std::fs;

use serde_json::json;

use crate::hooks::adapters::HookFormat;
use crate::hooks::eval::{evaluate_hook_formatted, HookEvent, HookOpts};
use crate::hooks::install::{apply_hooks_json, HookPlatform};
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
use crate::verify_receipt::{record_run_receipt, VerifyTier};

fn run_git(repo: &Path, args: &[&str]) {
    let out = crate::kit::isolated_git_cmd(repo)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .expect("git");
    assert!(out.status.success(), "git {:?} failed", args);
}

fn init_repo(prefix: &str) -> PathBuf {
    let repo = unique_temp_dir(prefix);
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "test@example.invalid"]);
    run_git(&repo, &["config", "user.name", "LocAIlity Test"]);
    fs::write(repo.join("README.md"), "# Hello\n").unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src/lib.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "chore: init"]);
    repo
}

#[test]
fn detects_cross_platform_git_c_chained_cd_umbrella_gh_repo_and_worktree_mcp() {
    let tmp = std::env::temp_dir();
    let wt = tmp.join("locaility-my-wt");
    let cmd = format!("git.exe -C \"{}\" push -u origin feat/x", wt.display());
    let p = detect_push_or_pr_repo("run_command", &json!({"CommandLine": cmd}), &json!({}));
    assert_eq!(p, Some(wt));

    // Chained cd a && cd b resolves cumulatively instead of overwriting!
    let proj_a = tmp.join("locaility-umb");
    let chain = format!(
        "cd \"{}\" && cd -- subproj && gh pr create --fill",
        proj_a.display()
    );
    let pr = detect_push_or_pr_repo("run_command", &json!({"command": chain}), &json!({}));
    assert_eq!(pr, Some(proj_a.join("subproj")));

    // Umbrella workspace with gh pr create --repo Owner/child-repo resolves child-repo!
    let umbrella = unique_temp_dir("locaility-gh-umb");
    let child = umbrella.join("child-repo");
    fs::create_dir_all(&child).unwrap();
    run_git(&child, &["init", "-b", "main"]);
    run_git(
        &child,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/TunedChaos/child-repo.git",
        ],
    );
    let umb_pr = detect_push_or_pr_repo(
        "run_command",
        &json!({"command": "gh pr create --repo TunedChaos/child-repo --fill"}),
        &json!({"cwd": umbrella.display().to_string()}),
    );
    assert_eq!(umb_pr, Some(child.clone()));

    // Git worktree whose folder name != repo name still matches MCP create_pull_request via remote.origin.url!
    let wt_dir = unique_temp_dir("locaility-wt-custom-folder");
    let _ = fs::remove_dir_all(&wt_dir);
    fs::write(child.join("README.md"), "# init\n").unwrap();
    run_git(&child, &["config", "user.email", "t@example.invalid"]);
    run_git(&child, &["config", "user.name", "Test"]);
    run_git(&child, &["add", "."]);
    run_git(&child, &["commit", "-m", "init"]);
    run_git(
        &child,
        &["worktree", "add", wt_dir.to_str().unwrap(), "-b", "feat/wt"],
    );
    let mcp_wt = detect_push_or_pr_repo(
        "create_pull_request",
        &json!({"owner": "TunedChaos", "repo": "child-repo"}),
        &json!({"workspaceRoot": wt_dir.display().to_string()}),
    );
    assert_eq!(mcp_wt, Some(wt_dir.clone()));

    let _ = fs::remove_dir_all(&wt_dir);
    let _ = fs::remove_dir_all(&umbrella);
}

#[test]
fn quoted_commit_message_with_git_push_or_cargo_test_is_not_falsely_blocked() {
    let _lock = lock_env();
    let _no_bypass = EnvGuard::remove("LOCAILITY_BYPASS_HOOKS");
    let _no_in_run = EnvGuard::remove("LOCAILITY_IN_RUN");

    // Quoted '; git push' inside commit message must NOT be classified as git push!
    let msg_cmd = "git commit -m \"feat: gate; git push checks verify receipts\"";
    assert!(
        detect_push_or_pr_repo("run_command", &json!({"command": msg_cmd}), &json!({})).is_none()
    );

    // Quoted '; cargo test' inside commit message must NOT trigger unwrapped_heavy_shell_cmd!
    let heavy_msg = "git commit -m \"docs: document cargo test --locked rule\"";
    assert!(crate::hooks::guards::unwrapped_heavy_shell_cmd(heavy_msg).is_none());
}

#[test]
fn major_change_warning_never_short_circuits_unwrapped_heavy_cmd_or_fires_on_read_file() {
    let _lock = lock_env();
    let _no_bypass = EnvGuard::remove("LOCAILITY_BYPASS_HOOKS");
    let _no_enf = EnvGuard::remove("LOCAILITY_HOOK_ENFORCEMENT");
    let _no_in_run = EnvGuard::remove("LOCAILITY_IN_RUN");
    let state = unique_temp_dir("locaility-major-no-shortcircuit");
    let opts = HookOpts {
        gateway_online_override: Some(true),
        ..HookOpts::default()
    };

    // Simulate 3 edited code files via PostToolUse.
    for f in ["a.rs", "b.rs", "c.rs"] {
        let _ = evaluate_hook_formatted(
            HookFormat::Claude,
            HookEvent::PostToolUse,
            &json!({"session_id": "s1", "tool_name": "Edit", "tool_input": {"file_path": f, "new_string": "fn x() {}\n"}}),
            &state,
            &opts,
        );
    }

    // 1. read_file must NOT consume or trigger unverified_major_change warning!
    let read_out = evaluate_hook_formatted(
        HookFormat::Default,
        HookEvent::PreToolUse,
        &json!({"session_id": "s1", "tool_name": "read_file", "tool_input": {"Path": "a.rs"}}),
        &state,
        &opts,
    );
    assert_eq!(read_out["decision"], "allow");
    assert!(read_out.get("warn").is_none());

    // 2. Unwrapped `cargo test` MUST still be DENIED (not short-circuited to Warn/Allow)!
    let raw_heavy = evaluate_hook_formatted(
        HookFormat::Claude,
        HookEvent::PreToolUse,
        &json!({"session_id": "s1", "tool_name": "Bash", "tool_input": {"command": "cargo test"}}),
        &state,
        &opts,
    );
    assert_eq!(
        raw_heavy["hookSpecificOutput"]["permissionDecision"],
        json!("deny")
    );

    // 3. Safe small edit surfaces the one-time unverified_major_change reminder!
    let remind_out = evaluate_hook_formatted(
        HookFormat::Default,
        HookEvent::PreToolUse,
        &json!({"session_id": "s1", "tool_name": "edit_file", "tool_input": {"Path": "d.rs", "Replacement": "fn d() {}\n"}}),
        &state,
        &opts,
    );
    assert_eq!(remind_out["warn"], json!(true));
    assert_eq!(remind_out["rule"], json!("unverified_major_change"));

    let _ = fs::remove_dir_all(&state);
}

#[test]
fn claude_and_gemini_post_tool_matchers_include_file_edit_tools() {
    let claude = apply_hooks_json(None, HookPlatform::Claude).to_string();
    assert!(claude.contains("Bash|Write|Edit|MultiEdit|mcp__.*"));
    let gemini = apply_hooks_json(None, HookPlatform::Gemini).to_string();
    assert!(gemini.contains("write_file|replace|run_shell_command"));
}

#[test]
fn blocks_push_and_pr_until_verified_reblocks_on_post_test_edit_and_allows_docs_only() {
    let _lock = lock_env();
    let _no_bypass = EnvGuard::remove("LOCAILITY_BYPASS_HOOKS");
    let repo = init_repo("locaility-vgate-repo");
    let state = unique_temp_dir("locaility-vgate-state");

    run_git(&repo, &["checkout", "-b", "docs/only"]);
    fs::write(repo.join("README.md"), "# Docs Update\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "docs: update"]);

    let push_cmd = format!("git -C \"{}\" push -u origin HEAD", repo.display());
    assert!(check_pre_tool_push_or_pr_gate(
        "run_command",
        &json!({"command": push_cmd}),
        &json!({}),
        &state,
        false,
    )
    .is_none());

    fs::write(repo.join("src/lib.rs"), "pub fn v() -> u32 { 2 }\n").unwrap();
    let out = check_pre_tool_push_or_pr_gate(
        "run_command",
        &json!({"command": push_cmd}),
        &json!({}),
        &state,
        false,
    )
    .expect("expected deny");
    assert!(matches!(
        out,
        PreToolOutcome::Deny { ref rule, .. } if rule == "unverified_code_before_pr"
    ));

    record_run_receipt(&state, &repo, &["cargo".into(), "test".into()], 0);
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "feat: v2"]);
    assert!(check_pre_tool_push_or_pr_gate(
        "run_command",
        &json!({"command": push_cmd}),
        &json!({}),
        &state,
        false,
    )
    .is_none());

    fs::write(repo.join("src/lib.rs"), "pub fn v() -> u32 { 3 }\n").unwrap();
    let pr_cmd = format!(
        "cd \"{}\" && gh pr create --title test --body ok",
        repo.display()
    );
    let pr_deny = check_pre_tool_push_or_pr_gate(
        "run_command",
        &json!({"command": pr_cmd}),
        &json!({}),
        &state,
        false,
    )
    .expect("expected pr deny after post-test tweak");
    assert!(matches!(pr_deny, PreToolOutcome::Deny { .. }));
    assert!(VerifyTier::FullPreflight > VerifyTier::Incremental);

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&state);
}

#[test]
fn git_helpers_ignore_inherited_git_dir_from_hooks() {
    let _lock = lock_env();
    let sentinel = unique_temp_dir("locaility-sentinel-git-dir");
    let _gd = EnvGuard::set("GIT_DIR", sentinel.to_str().unwrap());
    let repo = init_repo("locaility-isolated-repo");
    assert!(
        !sentinel.join("HEAD").exists(),
        "test git helper leaked into inherited GIT_DIR!"
    );
    assert!(repo.join(".git/HEAD").is_file());

    // Production helpers (resolve_git_toplevel on subdir, git_hook check, verify_gate origin URL)
    // must also ignore relative/foreign GIT_DIR exported by parent Git hooks.
    let subdir = repo.join("nested/sub");
    fs::create_dir_all(&subdir).unwrap();
    let _rel_gd = EnvGuard::set("GIT_DIR", ".git");
    let expected_repo = crate::verify_receipt::strip_windows_verbatim(
        fs::canonicalize(&repo).unwrap_or_else(|_| repo.clone()),
    );
    assert_eq!(
        crate::verify_receipt::resolve_git_toplevel(&subdir),
        Some(expected_repo),
        "resolve_git_toplevel on subdir must ignore inherited GIT_DIR=.git"
    );
    let hook_chk =
        crate::hooks::git_hook::run_git_hook_action(Some(&repo), None, &sentinel, "check", true);
    assert!(hook_chk.is_ok(), "git_hook check failed under GIT_DIR=.git");

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&sentinel);
}
