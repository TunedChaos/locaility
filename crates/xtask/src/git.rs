// crates/xtask/src/git.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared Git subprocess and strict semver helpers for `xtask`.

use std::cmp::Ordering;
use std::path::Path;
use std::process::{Command, Output};

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let s = raw.trim();
    let mut parts = s.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    let patch = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    for p in [major, minor, patch] {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    Some((
        major.parse().ok()?,
        minor.parse().ok()?,
        patch.parse().ok()?,
    ))
}

pub fn cmp_semver(a: (u64, u64, u64), b: (u64, u64, u64)) -> Ordering {
    a.0.cmp(&b.0)
        .then_with(|| a.1.cmp(&b.1))
        .then_with(|| a.2.cmp(&b.2))
}

pub const GIT_ENV_OVERRIDES: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_PREFIX",
    "GIT_QUARANTINE_PATH",
];

/// Strip inherited Git repository-override variables (set by `pre-push` / `pre-commit` hooks)
/// so explicit `-C <dir>` or temp-repo Git commands never target the parent hook repository.
pub fn sanitize_git_env(cmd: &mut Command) -> &mut Command {
    for &k in GIT_ENV_OVERRIDES {
        cmd.env_remove(k);
    }
    cmd
}

pub fn git_output(root: &Path, args: &[&str]) -> Result<Output, String> {
    let mut cmd = Command::new("git");
    sanitize_git_env(&mut cmd);
    cmd.arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|e| format!("failed to run git {:?}: {e}", args))
}

pub fn git_stdout(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = git_output(root, args)?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn is_git_work_tree(root: &Path) -> bool {
    git_output(root, &["rev-parse", "--is-inside-work-tree"]).is_ok_and(|o| o.status.success())
}

pub fn git_tracked_files(root: &Path) -> Result<Vec<String>, String> {
    let raw = git_stdout(root, &["ls-files", "-z"])?;
    Ok(raw
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect())
}

pub fn git_scrub_files(root: &Path) -> Result<Vec<String>, String> {
    let raw = git_stdout(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    let mut files: Vec<String> = raw
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

pub fn is_probably_binary(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(8192)];
    sample.contains(&0)
}

pub fn take_flag_val(
    cmd: &str,
    args: &[String],
    i: usize,
    flag: &str,
) -> Result<String, (i32, String)> {
    args.get(i + 1)
        .filter(|v| !v.is_empty() && !v.starts_with('-'))
        .cloned()
        .ok_or_else(|| (2, format!("{cmd}: missing value for {flag}")))
}
