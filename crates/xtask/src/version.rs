// crates/xtask/src/version.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure-Rust `bump-version` and `check-version` implementation.

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

use crate::git::{cmp_semver, git_output, git_stdout, parse_semver};

const WORKSPACE_CRATES: &[&str] = &[
    "locaility-gateway",
    "xtask",
    "locaility-core",
    "locaility-domain",
    "locaility-dashboard",
    "locaility-server",
    "locaility-cli",
];

fn bump_usage() -> &'static str {
    "usage: cargo xtask bump-version [patch|minor|major]
       cargo xtask bump-version --set X.Y.Z
       cargo xtask bump-version --sync
       cargo xtask bump-version --check"
}

fn read_first_line(path: &Path) -> Result<String, String> {
    let raw = fs::read_to_string(path).map_err(|_| format!("missing {}", path.display()))?;
    Ok(raw
        .lines()
        .next()
        .unwrap_or("")
        .trim_end_matches('\r')
        .trim()
        .to_string())
}

fn rewrite_cargo_toml_version(content: &str, ver: &str) -> Option<String> {
    let lines: Vec<&str> = content.lines().map(|l| l.trim_end_matches('\r')).collect();
    let mut section = "";
    let mut target_idx: Option<usize> = None;
    let mut fallback_idx: Option<usize> = None;

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed.trim_matches(|c| c == '[' || c == ']').trim();
            continue;
        }
        if let Some((lhs, rhs)) = trimmed.split_once('=') {
            let key = lhs.trim();
            if key == "version" && rhs.trim().starts_with('"') {
                if fallback_idx.is_none() {
                    fallback_idx = Some(idx);
                }
                if matches!(section, "workspace.package" | "package") && target_idx.is_none() {
                    target_idx = Some(idx);
                }
            }
        }
    }

    let chosen = target_idx.or(fallback_idx)?;
    let mut out = String::with_capacity(content.len() + 16);
    for (idx, line) in lines.iter().enumerate() {
        if idx == chosen {
            if let Some(q1) = line.find('"') {
                if let Some(q2_rel) = line[q1 + 1..].find('"') {
                    let q2 = q1 + 1 + q2_rel;
                    out.push_str(&line[..=q1]);
                    out.push_str(ver);
                    out.push_str(&line[q2..]);
                    out.push('\n');
                    continue;
                }
            }
            out.push_str(&format!("version = \"{ver}\"\n"));
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    Some(out)
}

fn rewrite_cargo_lock_version(content: &str, ver: &str) -> Option<String> {
    let lines: Vec<&str> = content.lines().map(|l| l.trim_end_matches('\r')).collect();
    let mut prev_ws_pkg = false;
    let mut saw_primary = false;
    let mut out = String::with_capacity(content.len() + 32);

    for line in &lines {
        let trimmed = line.trim();
        if prev_ws_pkg && trimmed.starts_with("version") && trimmed.contains('=') {
            if let Some(q1) = line.find('"') {
                if let Some(q2_rel) = line[q1 + 1..].find('"') {
                    let q2 = q1 + 1 + q2_rel;
                    out.push_str(&line[..=q1]);
                    out.push_str(ver);
                    out.push_str(&line[q2..]);
                    out.push('\n');
                    prev_ws_pkg = false;
                    continue;
                }
            }
        }
        prev_ws_pkg = false;
        if let Some((lhs, rhs)) = trimmed.split_once('=') {
            if lhs.trim() == "name" {
                let pkg = rhs.trim().trim_matches('"');
                if WORKSPACE_CRATES.contains(&pkg) {
                    prev_ws_pkg = true;
                    if matches!(pkg, "locaility-gateway" | "locaility-cli") {
                        saw_primary = true;
                    }
                }
            }
        }
        out.push_str(line);
        out.push('\n');
    }

    saw_primary.then_some(out)
}

fn collect_toml_targets(root: &Path) -> Result<Vec<(String, PathBuf)>, (i32, String)> {
    let mut targets = Vec::new();
    let root_toml = root.join("Cargo.toml");
    let gw_toml = root.join("gateway/Cargo.toml");
    if root_toml.is_file() {
        targets.push(("Cargo.toml".to_string(), root_toml));
        if gw_toml.is_file() {
            if let Ok(raw) = fs::read_to_string(&gw_toml) {
                if rewrite_cargo_toml_version(&raw, "0.0.0").is_some() {
                    targets.push(("gateway/Cargo.toml".to_string(), gw_toml));
                }
            }
        }
    } else if gw_toml.is_file() {
        targets.push(("gateway/Cargo.toml".to_string(), gw_toml));
    } else {
        return Err((2, "bump-version: missing Cargo.toml".to_string()));
    }
    Ok(targets)
}

fn resolve_lock_target(root: &Path) -> Result<(String, PathBuf), (i32, String)> {
    let root_lock = root.join("Cargo.lock");
    if root_lock.is_file() {
        return Ok(("Cargo.lock".to_string(), root_lock));
    }
    let gw_lock = root.join("gateway/Cargo.lock");
    if gw_lock.is_file() {
        return Ok(("gateway/Cargo.lock".to_string(), gw_lock));
    }
    Err((2, "bump-version: missing Cargo.lock".to_string()))
}

fn sync_copies(root: &Path, ver: &str, write: bool) -> Result<(), (i32, String)> {
    let tomls = collect_toml_targets(root)?;
    let (lock_rel, lock_path) = resolve_lock_target(root)?;
    let mut out_of_sync = Vec::new();

    for (rel, path) in tomls {
        let cur = fs::read_to_string(&path)
            .map_err(|e| (2, format!("bump-version: cannot read {rel}: {e}")))?;
        let cur_norm = cur.replace("\r\n", "\n");
        let next = rewrite_cargo_toml_version(&cur_norm, ver)
            .ok_or_else(|| (2, format!("bump-version: no version line found in {rel}")))?;
        if cur_norm != next {
            if write {
                fs::write(&path, next)
                    .map_err(|e| (2, format!("bump-version: cannot write {rel}: {e}")))?;
            } else {
                out_of_sync.push(rel);
            }
        }
    }

    let cur_lock = fs::read_to_string(&lock_path)
        .map_err(|e| (2, format!("bump-version: cannot read {lock_rel}: {e}")))?;
    let cur_lock_norm = cur_lock.replace("\r\n", "\n");
    let next_lock = rewrite_cargo_lock_version(&cur_lock_norm, ver).ok_or_else(|| {
        (
            2,
            format!("bump-version: no primary package version in {lock_rel}"),
        )
    })?;
    if cur_lock_norm != next_lock {
        if write {
            fs::write(&lock_path, next_lock)
                .map_err(|e| (2, format!("bump-version: cannot write {lock_rel}: {e}")))?;
        } else {
            out_of_sync.push(lock_rel);
        }
    }

    if !out_of_sync.is_empty() {
        println!("out of sync with VERSION {ver}: {}", out_of_sync.join(", "));
        return Err((1, String::new()));
    }
    Ok(())
}

pub fn run_bump_version(root: &Path, args: &[String]) -> Result<(), (i32, String)> {
    let mut check = false;
    let mut sync = false;
    let mut set_ver: Option<String> = None;
    let mut bump: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--check" => check = true,
            "--sync" => sync = true,
            "--set" => {
                let Some(v) = args.get(i + 1) else {
                    return Err((
                        2,
                        format!("{}\nbump-version: --set needs X.Y.Z", bump_usage()),
                    ));
                };
                set_ver = Some(v.clone());
                i += 1;
            }
            "-h" | "--help" | "help" => {
                println!("{}", bump_usage());
                return Ok(());
            }
            other if other.starts_with("--") => {
                return Err((
                    2,
                    format!("{}\nbump-version: unknown option {other}", bump_usage()),
                ));
            }
            other => {
                if bump.is_some() {
                    return Err((
                        2,
                        format!("{}\nbump-version: too many arguments", bump_usage()),
                    ));
                }
                bump = Some(other.to_string());
            }
        }
        i += 1;
    }

    let version_file = root.join("VERSION");
    if !version_file.is_file() {
        return Err((2, "bump-version: VERSION file missing".to_string()));
    }
    let mut ver = read_first_line(&version_file).map_err(|e| (2, format!("bump-version: {e}")))?;

    if let Some(sv) = &set_ver {
        if parse_semver(sv).is_none() {
            return Err((
                2,
                format!("{}\nbump-version: --set needs X.Y.Z", bump_usage()),
            ));
        }
        ver = sv.trim().to_string();
    }

    if check {
        if parse_semver(&ver).is_none() {
            println!("VERSION is not X.Y.Z: {ver}");
            return Err((1, String::new()));
        }
        sync_copies(root, &ver, false)?;
        println!("version {ver}, all copies in sync");
        return Ok(());
    }

    if !sync && set_ver.is_none() {
        let kind = bump.as_deref().unwrap_or("patch");
        let Some((maj, min, pat)) = parse_semver(&ver) else {
            return Err((2, format!("bump-version: VERSION is not X.Y.Z: {ver}")));
        };
        ver = match kind {
            "major" => format!("{}.0.0", maj + 1),
            "minor" => format!("{maj}.{}.0", min + 1),
            "patch" => format!("{maj}.{min}.{}", pat + 1),
            other => {
                return Err((
                    2,
                    format!("{}\nbump-version: unknown bump kind {other}", bump_usage()),
                ))
            }
        };
    }

    fs::write(&version_file, format!("{ver}\n"))
        .map_err(|e| (2, format!("bump-version: cannot write VERSION: {e}")))?;
    sync_copies(root, &ver, true)?;
    println!("{ver}");
    Ok(())
}

fn version_at_rev(root: &Path, rev: &str) -> Option<(String, (u64, u64, u64))> {
    let spec = format!("{rev}:VERSION");
    let raw = git_stdout(root, &["show", &spec]).ok()?;
    let first = raw
        .lines()
        .next()?
        .trim_end_matches('\r')
        .trim()
        .to_string();
    let parsed = parse_semver(&first)?;
    Some((first, parsed))
}

pub fn run_check_version(root: &Path, args: &[String]) -> Result<(), (i32, String)> {
    let mut each_commit = false;
    let mut base: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "--each-commit" => each_commit = true,
            "-h" | "--help" | "help" => {
                println!("usage: cargo xtask check-version [--each-commit] [BASE]");
                return Ok(());
            }
            other if other.starts_with("--") => {
                return Err((2, format!("check-version: unknown option {other}")));
            }
            other => {
                if base.is_some() {
                    return Err((2, "check-version: too many arguments".to_string()));
                }
                base = Some(other.to_string());
            }
        }
    }
    let base = base.unwrap_or_else(|| "HEAD~1".to_string());

    run_bump_version(root, &["--check".to_string()])?;

    let now_str =
        read_first_line(&root.join("VERSION")).map_err(|e| (1, format!("check-version: {e}")))?;
    let Some(now_ver) = parse_semver(&now_str) else {
        println!("VERSION is not a valid X.Y.Z semver");
        return Err((1, String::new()));
    };

    let base_commit = format!("{base}^{{commit}}");
    let base_exists = git_output(root, &["rev-parse", "--verify", "--quiet", &base_commit])
        .is_ok_and(|o| o.status.success());
    if !base_exists {
        println!("base {base} not found; skipping the increase check");
        return Ok(());
    }

    let Some((before_str, before_ver)) = version_at_rev(root, &base) else {
        println!("base {base} has no VERSION file; {now_str} accepted");
        return Ok(());
    };

    let range = format!("{base}..HEAD");
    let commits_raw =
        git_stdout(root, &["rev-list", "--first-parent", "--reverse", &range]).unwrap_or_default();
    let mut commit_count = 0usize;

    for sha in commits_raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
        commit_count += 1;
        if each_commit {
            let short = &sha[..sha.len().min(7)];
            let Some((cur_s, cur_v)) = version_at_rev(root, sha) else {
                println!("commit {short} has missing or invalid VERSION");
                return Err((1, String::new()));
            };
            let parents = git_stdout(root, &["show", "-s", "--format=%P", sha]).unwrap_or_default();
            for parent in parents.split_whitespace() {
                let Some((p_s, p_v)) = version_at_rev(root, parent) else {
                    continue;
                };
                if cmp_semver(cur_v, p_v) == Ordering::Less {
                    let p_short = &parent[..parent.len().min(7)];
                    println!("commit {short} lowered VERSION {cur_s} (parent {p_short} was {p_s})");
                    return Err((1, String::new()));
                }
            }
        }
    }

    if cmp_semver(now_ver, before_ver) != Ordering::Greater {
        println!(
            "VERSION {now_str} was not increased since {base} ({before_str}); run cargo xtask bump-version"
        );
        return Err((1, String::new()));
    }

    if commit_count > 0 {
        println!("version increased: {before_str} -> {now_str} ({commit_count} commit(s) checked)");
    } else {
        println!("version increased: {before_str} -> {now_str}");
    }
    Ok(())
}
