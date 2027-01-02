// gateway/src/verify_receipt_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and regression tests for `verify_receipt`.

use super::*;
use std::fs;
use std::process::Command;

use crate::kit::test_env::unique_temp_dir;

fn run_git(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .expect("git command");
    assert!(out.status.success(), "git {:?} failed", args);
}

fn init_temp_repo(prefix: &str) -> PathBuf {
    let repo = unique_temp_dir(prefix);
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "test@example.invalid"]);
    run_git(&repo, &["config", "user.name", "LocAIlity Test"]);
    fs::write(repo.join("README.md"), "# Sample\n").unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
    )
    .unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "chore: initial"]);
    repo
}

#[test]
fn fingerprint_stays_invariant_across_test_then_stage_then_commit_and_mutates_on_edit() {
    let repo = init_temp_repo("locaility-verify-fp");
    let state = unique_temp_dir("locaility-verify-fp-state");

    fs::write(
        repo.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a + b + 1 }\n",
    )
    .unwrap();
    fs::write(repo.join("src/extra.rs"), "pub const X: usize = 7;\n").unwrap();

    let fp_unstaged = compute_repo_code_fingerprint(&repo).expect("unstaged fingerprint");
    let cmd: Vec<String> = vec!["cargo".into(), "test".into(), "--locked".into()];
    record_run_receipt(&state, &repo, &cmd, 0);
    assert!(check_repo_verified(&state, &repo, VerifyTier::FullPreflight).is_ok());

    run_git(&repo, &["add", "."]);
    let fp_staged = compute_repo_code_fingerprint(&repo).expect("staged fingerprint");
    assert_eq!(fp_unstaged, fp_staged);

    run_git(&repo, &["commit", "-m", "feat: add extra"]);
    let fp_committed = compute_repo_code_fingerprint(&repo).expect("committed fingerprint");
    assert_eq!(fp_unstaged, fp_committed);
    assert!(check_repo_verified_for_push(&state, &repo, VerifyTier::FullPreflight).is_ok());

    fs::write(repo.join("README.md"), "# Updated Docs\n").unwrap();
    assert!(check_repo_verified_for_push(&state, &repo, VerifyTier::FullPreflight).is_ok());

    fs::write(repo.join("src/extra.rs"), "pub const X: usize = 8;\n").unwrap();
    let err = check_repo_verified_for_push(&state, &repo, VerifyTier::FullPreflight).unwrap_err();
    assert!(err.contains("llm-use run --errors-only --"));

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&state);
}

#[test]
fn partial_commit_omitting_untracked_or_unstaged_code_fails_push_verification() {
    let repo = init_temp_repo("locaility-verify-partial");
    let state = unique_temp_dir("locaility-verify-partial-state");

    // Modify tracked src/lib.rs AND create untracked src/helper.rs, then run tests.
    fs::write(repo.join("src/lib.rs"), "mod helper;\npub fn x() {}\n").unwrap();
    fs::write(repo.join("src/helper.rs"), "pub fn h() {}\n").unwrap();
    record_run_receipt(&state, &repo, &["cargo".into(), "test".into()], 0);

    // Commit ONLY tracked src/lib.rs (`git commit -am`), forgetting untracked src/helper.rs!
    run_git(&repo, &["commit", "-am", "feat: partial broken commit"]);
    let err = check_repo_verified_for_push(&state, &repo, VerifyTier::FullPreflight).unwrap_err();
    assert!(
        err.contains("uncommitted") || err.contains("HEAD"),
        "expected HEAD vs working-tree divergence error, got: {err}"
    );

    // Adding and amending src/helper.rs aligns HEAD with the verified working tree.
    run_git(&repo, &["add", "src/helper.rs"]);
    run_git(&repo, &["commit", "--amend", "--no-edit"]);
    assert!(check_repo_verified_for_push(&state, &repo, VerifyTier::FullPreflight).is_ok());

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&state);
}

#[test]
fn docs_only_branch_fast_paths_while_rules_md_and_multi_commit_main_require_verify() {
    let repo = init_temp_repo("locaility-verify-docs");
    run_git(&repo, &["checkout", "-b", "docs/update"]);
    fs::write(repo.join("README.md"), "# Docs Only\n").unwrap();
    fs::create_dir_all(repo.join("docs/wiki")).unwrap();
    fs::write(repo.join("docs/wiki/Home.md"), "Wiki page\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "docs: update readme and wiki"]);

    assert!(!has_code_changes_against_base(&repo, Some("main")));
    assert!(!has_code_changes_against_base(&repo, None));

    // rules/local-first.md (embedded via include_str!) and .gitattributes ARE code-affecting!
    assert!(is_code_affecting_path("rules/local-first.md"));
    assert!(is_code_affecting_path(".gitattributes"));
    assert!(!is_code_affecting_path("docs/rules-guide.md"));

    // Multi-commit directly on main (no origin/main) with Commit 1 code + Commit 2 docs MUST NOT bypass via HEAD~1!
    run_git(&repo, &["checkout", "main"]);
    fs::write(repo.join("src/lib.rs"), "pub fn changed_on_main() {}\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "feat: code commit 1"]);
    fs::write(repo.join("README.md"), "# trailing doc commit\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "docs: commit 2"]);
    assert!(
        has_code_changes_against_base(&repo, None),
        "direct main push without distinct base ref must fail closed instead of checking only HEAD~1"
    );

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn classifies_redirection_bash_lc_umbrella_script_paths_and_symlinks() {
    let umbrella = unique_temp_dir("locaility-verify-umbrella");
    let repo = umbrella.join("subrepo");
    fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "test@example.invalid"]);
    run_git(&repo, &["config", "user.name", "LocAIlity Test"]);
    fs::create_dir_all(repo.join("scripts")).unwrap();
    fs::write(repo.join("scripts/release-preflight.sh"), "#!/bin/sh\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "init"]);

    // 2>&1 before --skip-cargo-test must NOT detach --skip-cargo-test into another segment!
    let redir_cmd = vec![
        "bash".to_string(),
        "-lc".to_string(),
        "./scripts/release-preflight.sh 2>&1 --skip-cargo-test".to_string(),
    ];
    assert_eq!(
        classify_verify_command(&redir_cmd, &repo),
        Some(VerifyTier::Incremental)
    );

    // Running script via path from umbrella dir records receipt against subrepo!
    let state = unique_temp_dir("locaility-verify-umbrella-state");
    let script_path = repo
        .join("scripts/release-preflight.sh")
        .display()
        .to_string();
    record_run_receipt(&state, &umbrella, &[script_path], 0);
    assert!(check_repo_verified(&state, &repo, VerifyTier::FullPreflight).is_ok());

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("nonexistent-target", repo.join("broken_link.rs")).unwrap();
        assert!(
            compute_repo_code_fingerprint(&repo).is_some(),
            "broken symlink must not break fingerprinting"
        );
    }

    let _ = fs::remove_dir_all(&umbrella);
    let _ = fs::remove_dir_all(&state);
}

#[test]
fn classifies_cargo_xtask_preflight_and_recommends_xtask_when_present() {
    let repo = init_temp_repo("locaility-verify-xtask");
    fs::create_dir_all(repo.join("crates/xtask")).unwrap();
    fs::write(
        repo.join("crates/xtask/Cargo.toml"),
        "[package]\nname = \"xtask\"\n",
    )
    .unwrap();
    assert_eq!(
        recommended_verify_command(&repo),
        "cargo xtask preflight --base origin/main"
    );
    let full: Vec<String> = ["cargo", "xtask", "preflight", "--base", "origin/main"]
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(
        classify_verify_command(&full, &repo),
        Some(VerifyTier::FullPreflight)
    );
    let skipped: Vec<String> = ["cargo", "xtask", "preflight", "--skip-cargo-test"]
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(
        classify_verify_command(&skipped, &repo),
        Some(VerifyTier::Incremental)
    );
    let unit: Vec<String> = ["cargo", "test", "--locked"]
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(
        classify_verify_command(&unit, &repo),
        Some(VerifyTier::Incremental)
    );
    let _ = fs::remove_dir_all(&repo);
}
