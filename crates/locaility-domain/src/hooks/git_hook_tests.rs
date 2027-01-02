// crates/locaility-domain/src/hooks/git_hook_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for direct multi-call `pre-push` hook installation and receipt verification.

use super::*;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

fn run_git(repo: &Path, args: &[&str]) {
    let out = crate::kit::isolated_git_cmd(repo)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .output()
        .unwrap();
    assert!(out.status.success());
}

fn init_repo(prefix: &str) -> PathBuf {
    let repo = unique_temp_dir(prefix);
    run_git(&repo, &["init", "-b", "main"]);
    repo
}

#[test]
fn installs_checks_backs_up_user_hook_and_removes_cleanly() {
    let repo = init_repo("locaility-git-hook-repo");
    let state = unique_temp_dir("locaility-git-hook-state");
    let hook_path = repo.join(".git").join("hooks").join("pre-push");

    let chk0 = run_git_hook_action(Some(&repo), None, &state, "check", true).unwrap();
    assert_eq!(chk0["status"], "missing");

    fs::create_dir_all(hook_path.parent().unwrap()).unwrap();
    fs::write(&hook_path, "#!/bin/sh\necho custom user hook\n").unwrap();

    let dry = run_git_hook_action(Some(&repo), None, &state, "install", true).unwrap();
    assert_eq!(dry["action"], "update");
    assert!(fs::read_to_string(&hook_path)
        .unwrap()
        .contains("custom user hook"));

    let ins = run_git_hook_action(Some(&repo), None, &state, "install", false).unwrap();
    assert_eq!(ins["action"], "update");
    let bak = ins["backup"].as_str().expect("backup path");
    assert!(Path::new(bak).is_file());

    #[cfg(unix)]
    {
        let meta = fs::symlink_metadata(&hook_path).unwrap();
        assert!(
            meta.file_type().is_symlink(),
            "pre-push must be a direct symlink to Rust binary"
        );
    }

    let ins2 = run_git_hook_action(Some(&repo), None, &state, "install", false).unwrap();
    assert_eq!(ins2["action"], "unchanged");
    let chk1 = run_git_hook_action(Some(&repo), None, &state, "check", true).unwrap();
    assert_eq!(chk1["status"], "ok");

    let rem = run_git_hook_action(Some(&repo), None, &state, "remove", false).unwrap();
    assert_eq!(rem["action"], "remove");
    assert!(!hook_path.exists());

    // Legacy managed shell stub upgrades in-place without writing a second user backup.
    fs::write(&hook_path, format!("#!/bin/sh\n{MANAGED_MARKER}\nexit 0\n")).unwrap();
    let chk_stale = run_git_hook_action(Some(&repo), None, &state, "check", true).unwrap();
    assert_eq!(chk_stale["status"], "stale");
    assert_eq!(chk_stale["managed"], true);
    let upg = run_git_hook_action(Some(&repo), None, &state, "install", false).unwrap();
    assert_eq!(upg["action"], "update");
    assert!(upg.get("backup").is_none());

    assert!(should_skip_pre_push_refs(
        "(delete) 0000000000000000000000000000000000000000 refs/heads/old abcdef123456\n"
    ));
    assert!(!should_skip_pre_push_refs(
        "refs/heads/main 1111111111111111111111111111111111111111 refs/heads/main 0000000000000000000000000000000000000000\n"
    ));
    assert!(!should_skip_pre_push_refs(""));

    // Stale hardlinked/copied managed binary hook (>16 KiB with embedded binary marker)
    // stays recognized as managed/stale without generating a bogus user backup.
    let _ = fs::remove_file(&hook_path);
    let mut fake_pe = vec![b'M', b'Z'];
    fake_pe.extend(vec![0u8; 20_000]);
    fake_pe.extend_from_slice(b"locaility-gateway");
    fake_pe.extend(vec![0u8; 128]);
    fs::write(&hook_path, &fake_pe).unwrap();
    let chk_pe = run_git_hook_action(Some(&repo), None, &state, "check", true).unwrap();
    assert_eq!(chk_pe["status"], "stale");
    assert_eq!(chk_pe["managed"], true);
    let upg_pe = run_git_hook_action(Some(&repo), None, &state, "install", false).unwrap();
    assert_eq!(upg_pe["action"], "update");
    assert!(upg_pe.get("backup").is_none());

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&state);
}

#[test]
fn record_verify_and_pre_push_verify_fast_path_when_receipt_matches() {
    let _lock = lock_env();
    let _no_bypass = EnvGuard::remove("LOCAILITY_BYPASS_HOOKS");
    let repo = init_repo("locaility-pre-push-exec");
    let state = unique_temp_dir("locaility-pre-push-exec-state");
    run_git(&repo, &["config", "user.email", "t@example.invalid"]);
    run_git(&repo, &["config", "user.name", "Test"]);
    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "init"]);
    fs::write(repo.join("lib.rs"), "pub fn ok() {}\n").unwrap();
    run_git(&repo, &["add", "lib.rs"]);
    run_git(&repo, &["commit", "-m", "feat: add lib"]);

    let rec_code = try_run_hook_helper(
        &[
            "record-verify".into(),
            "--tier".into(),
            "full-preflight".into(),
            "--project".into(),
            repo.display().to_string(),
        ],
        &state,
    );
    assert_eq!(rec_code, Some(0));

    let verify_code = try_run_hook_helper(
        &[
            "pre-push-verify".into(),
            "--project".into(),
            repo.display().to_string(),
        ],
        &state,
    );
    assert_eq!(verify_code, Some(0));

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&state);
}
