// crates/xtask/src/preflight.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Full CI-parity release preflight orchestrator (`cargo xtask preflight`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::git::{git_output, git_stdout};

fn usage() -> &'static str {
    "Usage: cargo xtask preflight [options]

Options:
  --base <ref>           Compare version bump, interface freeze, and dashboard
                         diff against git ref (e.g. origin/main)
  --with-playwright      Force running cargo xtask playwright
  --skip-playwright      Disable automatic Playwright run even if dashboard/ changed
  --skip-cargo-test      Skip cargo test (dev-only; does not stamp preflight receipt)
  --skip-release-build   Skip cargo build --release --locked (dev-only; does not
                         stamp preflight receipt)
  -h, --help             Show this help"
}

fn step(title: &str) {
    println!("\n==> {title}");
}

fn run_cmd(
    cwd: &Path,
    bin: &str,
    args: &[&str],
    envs: &[(&str, &str)],
) -> Result<(), (i32, String)> {
    let mut cmd = Command::new(bin);
    cmd.current_dir(cwd).args(args);
    for &(k, v) in envs {
        cmd.env(k, v);
    }
    let status = cmd.status().map_err(|e| {
        (
            1,
            format!(
                "preflight: failed to execute `{bin} {}`: {e}",
                args.join(" ")
            ),
        )
    })?;
    if !status.success() {
        return Err((
            status.code().unwrap_or(1),
            format!("preflight: `{bin} {}` failed", args.join(" ")),
        ));
    }
    Ok(())
}

fn collect_dashboard_test_files(root: &Path) -> Vec<String> {
    let dir = root.join("dashboard/tests");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<String> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.ends_with(".test.mjs"))
        })
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    files.sort();
    files
}

fn drain_local_if_outside_llm_use(target_dir: &Path) {
    if std::env::var("LOCAILITY_IN_RUN").as_deref() == Ok("1") {
        return;
    }
    std::env::set_var("LOCAILITY_IN_RUN", "1");
    let ok = Command::new("locaility")
        .args(["hook", "drain-local"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        let ext = if cfg!(windows) { ".exe" } else { "" };
        let rel = target_dir
            .join("release")
            .join(format!("locaility-gateway{ext}"));
        if rel.is_file() {
            let _ = Command::new(rel)
                .args(["hook", "drain-local"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

pub fn run_preflight(root: &Path, args: &[String]) -> Result<(), (i32, String)> {
    let mut base_ref = String::new();
    let mut with_playwright = false;
    let mut skip_playwright = false;
    let mut skip_cargo_test = false;
    let mut skip_release_build = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--base" => {
                base_ref = crate::git::take_flag_val("preflight", args, i, "--base")?;
                i += 2;
            }
            "--with-playwright" => {
                with_playwright = true;
                i += 1;
            }
            "--skip-playwright" => {
                skip_playwright = true;
                i += 1;
            }
            "--skip-cargo-test" => {
                skip_cargo_test = true;
                i += 1;
            }
            "--skip-release-build" => {
                skip_release_build = true;
                i += 1;
            }
            "-h" | "--help" => {
                println!("{}", usage());
                return Ok(());
            }
            other => {
                return Err((
                    2,
                    format!("preflight: unknown option: {other}\n{}", usage()),
                ));
            }
        }
    }

    let target_dir = std::env::var("CARGO_TARGET_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));

    drain_local_if_outside_llm_use(&target_dir);

    if !with_playwright && !skip_playwright {
        let mut dash_dirty = false;
        if !base_ref.is_empty()
            && git_output(root, &["rev-parse", "--verify", &base_ref])
                .is_ok_and(|o| o.status.success())
        {
            let range = format!("{base_ref}...HEAD");
            if git_output(root, &["diff", "--quiet", &range, "--", "dashboard/"])
                .is_ok_and(|o| !o.status.success())
            {
                dash_dirty = true;
            }
        }
        if git_stdout(root, &["status", "--porcelain", "--", "dashboard/"])
            .is_ok_and(|s| !s.trim().is_empty())
        {
            dash_dirty = true;
        }
        if dash_dirty {
            with_playwright = true;
        }
    }

    step("Version alignment check");
    crate::version::run_bump_version(root, &["--check".into()])?;
    if !base_ref.is_empty() {
        crate::version::run_check_version(root, std::slice::from_ref(&base_ref))?;
    }

    step("Code size, repository hygiene, and scrub checks");
    crate::file_size::run_check_file_size(root, &["--strict-baseline".into()])?;
    let mut repo_args = Vec::new();
    if root.join("scripts/bench-cloud.mjs").exists()
        || root.join("scripts/distributed-local-test.sh").exists()
    {
        // Transitional mode before Phase 2 removes remaining non-installer scripts.
    } else {
        repo_args.push("--strict-rust-only".to_string());
    }
    crate::repo_hygiene::run_check_repo(root, &repo_args)?;
    crate::repo_hygiene::run_scrub(root, &[])?;

    step(
        "Interface freeze, docs sync, third-party notices, Homebrew self-test, and wiki validation",
    );
    if !base_ref.is_empty() {
        crate::interface_freeze::run_check_interface_freeze(
            root,
            &["--base".into(), base_ref.clone()],
        )?;
    } else {
        crate::interface_freeze::run_check_interface_freeze(root, &[])?;
    }
    crate::docs_sync::run_check_docs_sync(root, &[])?;
    crate::notices::run_notices(root, &["--check".into()])?;
    crate::homebrew::run_render_homebrew_formula(root, &["--check".into()])?;
    crate::wiki::run_sync_wiki(root, &["--dry-run".into()])?;

    step("Dashboard unit tests, typecheck, and static bundle build");
    let npm_bin = if cfg!(windows) { "npm.cmd" } else { "npm" };
    let dash_dir = root.join("dashboard");
    if !dash_dir.join("node_modules").is_dir() {
        run_cmd(
            root,
            npm_bin,
            &[
                "--prefix",
                dash_dir.to_str().unwrap(),
                "ci",
                "--no-audit",
                "--no-fund",
            ],
            &[],
        )?;
    }
    let test_files = collect_dashboard_test_files(root);
    let mut node_args = vec!["--test"];
    for tf in &test_files {
        node_args.push(tf.as_str());
    }
    run_cmd(root, "node", &node_args, &[])?;
    run_cmd(
        root,
        npm_bin,
        &["--prefix", dash_dir.to_str().unwrap(), "run", "check"],
        &[],
    )?;
    run_cmd(
        root,
        npm_bin,
        &["--prefix", dash_dir.to_str().unwrap(), "run", "build"],
        &[],
    )?;

    step("Rust format and clippy");
    run_cmd(root, "cargo", &["fmt", "--all", "--", "--check"], &[])?;
    run_cmd(
        root,
        "cargo",
        &[
            "clippy",
            "--workspace",
            "--locked",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ],
        &[("LOCAILITY_SKIP_DASHBOARD_BUILD", "1")],
    )?;

    step("Supply-chain audit (cargo-deny)");
    run_cmd(
        root,
        "cargo-deny",
        &["--locked", "check", "advisories", "licenses", "sources"],
        &[],
    )?;

    if !skip_release_build {
        step("Rust release compile check (CI parity)");
        run_cmd(
            root,
            "cargo",
            &["build", "--release", "--locked"],
            &[("LOCAILITY_SKIP_DASHBOARD_BUILD", "1")],
        )?;
    }

    if !skip_cargo_test {
        step("Full Rust unit, integration, and chaos test suite");
        run_cmd(
            root,
            "cargo",
            &["test", "--workspace", "--locked"],
            &[("LOCAILITY_SKIP_DASHBOARD_BUILD", "1")],
        )?;
    }

    let ext = if cfg!(windows) { ".exe" } else { "" };
    if with_playwright {
        step("Dashboard Playwright verification");
        let mut pw_bin = target_dir
            .join("release")
            .join(format!("locaility-gateway{ext}"));
        if skip_release_build || !pw_bin.is_file() {
            run_cmd(
                root,
                "cargo",
                &["build", "--locked"],
                &[("LOCAILITY_SKIP_DASHBOARD_BUILD", "1")],
            )?;
            pw_bin = target_dir
                .join("debug")
                .join(format!("locaility-gateway{ext}"));
        }
        crate::playwright::run_playwright(root, &["--bin".into(), pw_bin.display().to_string()])?;
    }

    if !skip_cargo_test && !skip_release_build {
        let rec_bin = target_dir
            .join("release")
            .join(format!("locaility-gateway{ext}"));
        if rec_bin.is_file() {
            let _ = Command::new(&rec_bin)
                .args([
                    "hook",
                    "record-verify",
                    "--tier",
                    "full-preflight",
                    "--project",
                ])
                .arg(root)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    let ver = fs::read_to_string(root.join("VERSION"))
        .unwrap_or_default()
        .trim()
        .to_string();
    println!("\npreflight: ALL GATES PASSED (version {ver})");
    Ok(())
}
