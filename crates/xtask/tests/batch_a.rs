// crates/xtask/tests/batch_a.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! TDD integration tests for xtask Batch A gates (version, file-size, check-repo, scrub, homebrew).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempRepo {
    path: PathBuf,
}

impl TempRepo {
    fn new(tag: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "locaility-xtask-test-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        run_git(&path, &["init", "-b", "main"]);
        run_git(&path, &["config", "user.email", "test@example.invalid"]);
        run_git(&path, &["config", "user.name", "Test"]);
        Self { path }
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    for k in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
    ] {
        cmd.env_remove(k);
    }
    let out = cmd.arg("-C").arg(dir).args(args).output().expect("git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn run_xtask(root: &Path, args: &[&str]) -> (i32, String, String) {
    let bin = env!("CARGO_BIN_EXE_xtask");
    let out = Command::new(bin)
        .args(args)
        .env("LOCAILITY_ROOT", root)
        .current_dir(root)
        .output()
        .expect("run xtask");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn bump_and_check_version_sync_and_history() {
    let repo = TempRepo::new("ver");
    let write_ws = |ver: &str| {
        fs::write(repo.path.join("VERSION"), format!("{ver}\n")).unwrap();
        fs::write(
            repo.path.join("Cargo.toml"),
            format!(
                "[workspace]\nmembers = [\"gateway\", \"crates/xtask\"]\n\n[workspace.package]\nversion = \"{ver}\"\n"
            ),
        )
        .unwrap();
        fs::write(
            repo.path.join("Cargo.lock"),
            format!(
                "version = 4\n\n[[package]]\nname = \"locaility-gateway\"\nversion = \"{ver}\"\n\n[[package]]\nname = \"xtask\"\nversion = \"{ver}\"\n"
            ),
        )
        .unwrap();
    };

    write_ws("0.1.0");
    run_git(&repo.path, &["add", "."]);
    run_git(&repo.path, &["commit", "-m", "init 0.1.0"]);
    let init_sha = run_git(&repo.path, &["rev-parse", "HEAD"]);

    let (code, out, err) = run_xtask(&repo.path, &["bump-version", "--check"]);
    assert_eq!(code, 0, "check failed: {out}{err}");
    assert!(out.contains("version 0.1.0, all copies in sync"));

    // Windows core.autocrlf=true checkouts have CRLF line endings; --check must accept them.
    for name in ["VERSION", "Cargo.toml", "Cargo.lock"] {
        let p = repo.path.join(name);
        let crlf = fs::read_to_string(&p).unwrap().replace('\n', "\r\n");
        fs::write(&p, crlf).unwrap();
    }
    let (code, out, err) = run_xtask(&repo.path, &["bump-version", "--check"]);
    assert_eq!(code, 0, "CRLF bump-version --check failed: {out}{err}");

    // Unchanged since HEAD fails check-version.
    let (code, out, err) = run_xtask(&repo.path, &["check-version", "HEAD"]);
    assert_eq!(code, 1, "expected unchanged fail: {out}{err}");
    assert!(format!("{out}{err}").contains("was not increased"));

    // bump-version patch -> 0.1.1 updates all three files and passes check-version.
    let (code, out, err) = run_xtask(&repo.path, &["bump-version"]);
    assert_eq!(code, 0, "bump failed: {out}{err}");
    assert_eq!(out.trim(), "0.1.1");
    assert!(fs::read_to_string(repo.path.join("Cargo.toml"))
        .unwrap()
        .contains("version = \"0.1.1\""));
    assert_eq!(
        fs::read_to_string(repo.path.join("Cargo.lock"))
            .unwrap()
            .matches("version = \"0.1.1\"")
            .count(),
        2
    );

    let (code, out, err) = run_xtask(&repo.path, &["check-version", "HEAD"]);
    assert_eq!(code, 0, "increased check failed: {out}{err}");

    run_git(&repo.path, &["add", "."]);
    run_git(&repo.path, &["commit", "-m", "bump 0.1.1"]);

    // Lowering in commit history fails --each-commit.
    write_ws("0.1.0");
    run_git(&repo.path, &["add", "."]);
    run_git(&repo.path, &["commit", "-m", "lower 0.1.0"]);
    let (code, out, err) = run_xtask(&repo.path, &["check-version", "--each-commit", &init_sha]);
    assert_eq!(code, 1);
    assert!(format!("{out}{err}").contains("lowered VERSION"));
}

#[test]
fn check_file_size_enforces_limit_and_ratchet_baseline() {
    let repo = TempRepo::new("filesize");
    fs::create_dir_all(repo.path.join("src")).unwrap();
    fs::write(repo.path.join("src/ok.rs"), "// src/ok.rs\nfn a() {}\n").unwrap();
    fs::write(
        repo.path.join("src/big.rs"),
        format!("// src/big.rs\n{}", "fn b() {}\n".repeat(11)),
    )
    .unwrap();
    run_git(&repo.path, &["add", "."]);

    let (code, out, _) = run_xtask(&repo.path, &["check-file-size", "--limit", "10"]);
    assert_eq!(code, 1);
    assert!(out.contains("src/big.rs"));

    let bl = repo.path.join(".file-size-baseline");
    fs::write(&bl, "# ratchet\n12 src/big.rs\n").unwrap();
    let (code, out, err) = run_xtask(
        &repo.path,
        &[
            "check-file-size",
            "--limit",
            "10",
            "--baseline",
            bl.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "baseline pass failed: {out}{err}");

    fs::write(
        repo.path.join("src/big.rs"),
        format!("// src/big.rs\n{}", "fn b() {}\n".repeat(12)),
    )
    .unwrap();
    let (code, out, _) = run_xtask(
        &repo.path,
        &[
            "check-file-size",
            "--limit",
            "10",
            "--baseline",
            bl.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 1);
    assert!(out.contains("exceeds baseline max 12"));

    fs::write(repo.path.join("src/big.rs"), "// src/big.rs\nfn b() {}\n").unwrap();
    let (code, out, _) = run_xtask(
        &repo.path,
        &[
            "check-file-size",
            "--limit",
            "10",
            "--baseline",
            bl.to_str().unwrap(),
            "--strict-baseline",
        ],
    );
    assert_eq!(code, 1);
    assert!(out.contains("remove from baseline"));
}

#[test]
fn check_repo_enforces_zero_python_path_headers_and_strict_rust_only() {
    let repo = TempRepo::new("check-repo");
    fs::create_dir_all(repo.path.join("crates/core/src")).unwrap();
    fs::create_dir_all(repo.path.join("dashboard/tests")).unwrap();
    fs::create_dir_all(repo.path.join("scripts")).unwrap();
    fs::write(
        repo.path.join("crates/core/src/lib.rs"),
        "// crates/core/src/lib.rs\npub fn ok() {}\n",
    )
    .unwrap();
    fs::write(
        repo.path.join("dashboard/tests/ui.test.mjs"),
        "// ui test\n",
    )
    .unwrap();
    fs::write(repo.path.join("scripts/install.sh"), "#!/bin/sh\necho ok\n").unwrap();
    fs::write(
        repo.path.join("scripts/install.ps1"),
        "#!/usr/bin/env pwsh\n",
    )
    .unwrap();
    run_git(&repo.path, &["add", "."]);

    let (code, out, err) = run_xtask(&repo.path, &["check-repo", "--strict-rust-only"]);
    assert_eq!(code, 0, "clean repo failed: {out}{err}");

    // Bad line-1 path header in Rust file fails.
    fs::write(
        repo.path.join("crates/core/src/lib.rs"),
        "// wrong/path.rs\npub fn ok() {}\n",
    )
    .unwrap();
    let (code, out, err) = run_xtask(&repo.path, &["check-repo"]);
    assert_eq!(code, 1);
    assert!(format!("{out}{err}").contains("crates/core/src/lib.rs"));
    fs::write(
        repo.path.join("crates/core/src/lib.rs"),
        "// crates/core/src/lib.rs\npub fn ok() {}\n",
    )
    .unwrap();

    // Non-installer script outside dashboard/ fails check-repo by default (no flag needed).
    fs::write(repo.path.join("scripts/extra.sh"), "#!/bin/sh\n").unwrap();
    run_git(&repo.path, &["add", "scripts/extra.sh"]);
    let (code, out, err) = run_xtask(&repo.path, &["check-repo"]);
    assert_eq!(code, 1, "expected default strict failure: {out}{err}");
    assert!(format!("{out}{err}").contains("scripts/extra.sh"));
}

#[test]
fn scrub_detects_pii_private_ips_tokens_and_em_dashes() {
    let repo = TempRepo::new("scrub");
    fs::write(
        repo.path.join("README.md"),
        "# Clean Repo\nLoopback 127.0.0.1 is fine.\n",
    )
    .unwrap();
    run_git(&repo.path, &["add", "."]);

    let (code, out, err) = run_xtask(&repo.path, &["scrub"]);
    assert_eq!(code, 0, "clean scrub failed: {out}{err}");
    assert!(out.contains("scrub: clean"));

    // Private RFC 1918 IP fails (constructed dynamically so scrub stays clean on repo).
    let priv_ip = format!("{}.{}.1.50", 192, 168);
    fs::write(
        repo.path.join("notes.txt"),
        format!("worker at {priv_ip}\n"),
    )
    .unwrap();
    let (code, out, err) = run_xtask(&repo.path, &["scrub"]);
    assert_eq!(code, 1);
    assert!(format!("{out}{err}").contains("private IP"));
    fs::remove_file(repo.path.join("notes.txt")).unwrap();

    // Em-dash fails.
    fs::write(repo.path.join("dash.md"), "bad \u{2014} dash\n").unwrap();
    let (code, out, err) = run_xtask(&repo.path, &["scrub"]);
    assert_eq!(code, 1);
    assert!(format!("{out}{err}").contains("em dash"));
}

#[test]
fn homebrew_formula_renders_and_self_checks_fail_closed() {
    let repo = TempRepo::new("brew");
    let (code, out, err) = run_xtask(&repo.path, &["render-homebrew-formula", "--check"]);
    assert_eq!(code, 0, "self-check failed: {out}{err}");
    assert!(out.contains("self-check ok"));
}
