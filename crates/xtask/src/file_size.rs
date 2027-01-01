// crates/xtask/src/file_size.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure-Rust `check-file-size` line-limit and ratchet-baseline validator.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::git::{git_tracked_files, is_probably_binary};

fn usage() -> &'static str {
    "Usage: cargo xtask check-file-size [--limit N] [--baseline PATH] [--strict-baseline]"
}

fn is_checked_code_path(rel: &str) -> bool {
    let ext = Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    if matches!(
        ext,
        "rs" | "sh" | "ps1" | "js" | "mjs" | "ts" | "css" | "html" | "rb" | "svelte"
    ) {
        return true;
    }
    if rel.starts_with("bin/") || rel.starts_with("scripts/") {
        let base = rel.rsplit('/').next().unwrap_or(rel);
        return !base.contains('.');
    }
    false
}

fn parse_baseline(path: &Path) -> Result<BTreeMap<String, usize>, (i32, String)> {
    let raw = fs::read_to_string(path).map_err(|e| {
        (
            1,
            format!(
                "check-file-size: error: cannot read baseline {}: {e}",
                path.display()
            ),
        )
    })?;
    let mut map = BTreeMap::new();
    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(max_s) = parts.next() else {
            continue;
        };
        let Ok(max_n) = max_s.parse::<usize>() else {
            eprintln!("check-file-size: warning: skipping malformed baseline line: {line}");
            continue;
        };
        let rest = line[max_s.len()..].trim();
        if rest.is_empty() {
            eprintln!("check-file-size: warning: skipping malformed baseline line: {line}");
            continue;
        }
        map.insert(rest.to_string(), max_n);
    }
    Ok(map)
}

pub fn run_check_file_size(root: &Path, args: &[String]) -> Result<(), (i32, String)> {
    let mut limit: usize = 750;
    let mut baseline_opt: Option<PathBuf> = None;
    let mut strict = false;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--limit" {
            let Some(v) = args.get(i + 1) else {
                return Err((
                    1,
                    "check-file-size: error: --limit requires a value".to_string(),
                ));
            };
            limit = v.parse::<usize>().map_err(|_| {
                (
                    1,
                    "check-file-size: error: --limit must be a non-negative integer".to_string(),
                )
            })?;
            i += 2;
        } else if let Some(v) = arg.strip_prefix("--limit=") {
            limit = v.parse::<usize>().map_err(|_| {
                (
                    1,
                    "check-file-size: error: --limit must be a non-negative integer".to_string(),
                )
            })?;
            i += 1;
        } else if arg == "--baseline" {
            let Some(v) = args.get(i + 1) else {
                return Err((
                    1,
                    "check-file-size: error: --baseline requires a value".to_string(),
                ));
            };
            baseline_opt = Some(PathBuf::from(v));
            i += 2;
        } else if let Some(v) = arg.strip_prefix("--baseline=") {
            baseline_opt = Some(PathBuf::from(v));
            i += 1;
        } else if arg == "--strict-baseline" {
            strict = true;
            i += 1;
        } else if matches!(arg, "-h" | "--help") {
            println!("{}", usage());
            return Ok(());
        } else {
            return Err((
                1,
                format!(
                    "check-file-size: error: unknown argument: {arg}\n{}",
                    usage()
                ),
            ));
        }
    }

    let baseline_map = if let Some(explicit) = baseline_opt {
        if !explicit.is_file() {
            return Err((
                1,
                format!(
                    "check-file-size: error: baseline file not found: {}",
                    explicit.display()
                ),
            ));
        }
        parse_baseline(&explicit)?
    } else {
        let default_bl = root.join(".file-size-baseline");
        if default_bl.is_file() {
            parse_baseline(&default_bl)?
        } else {
            BTreeMap::new()
        }
    };

    let tracked = git_tracked_files(root).map_err(|e| (2, format!("check-file-size: {e}")))?;
    let mut fail = false;
    let mut checked = BTreeSet::new();

    for rel in tracked {
        if !is_checked_code_path(&rel) {
            continue;
        }
        let full = root.join(&rel);
        if !full.is_file() {
            continue;
        }
        let Ok(bytes) = fs::read(&full) else {
            continue;
        };
        if !bytes.is_empty() && is_probably_binary(&bytes) {
            continue;
        }
        let lines = bytes.iter().filter(|&&b| b == b'\n').count()
            + usize::from(!bytes.is_empty() && *bytes.last().unwrap() != b'\n');
        checked.insert(rel.clone());

        if let Some(&bmax) = baseline_map.get(&rel) {
            if lines > bmax {
                println!("file-size: FAIL {rel}: {lines} lines exceeds baseline max {bmax}");
                fail = true;
            } else if lines <= limit {
                println!("file-size: note: {rel} has {lines} lines (limit {limit}); remove from baseline");
                if strict {
                    fail = true;
                }
            }
        } else if lines > limit {
            println!("file-size: FAIL {rel}: {lines} lines exceeds limit {limit}");
            fail = true;
        }
    }

    for bp in baseline_map.keys() {
        if !checked.contains(bp) {
            println!("file-size: note: baseline entry has no matching tracked file: {bp}");
            if strict {
                fail = true;
            }
        }
    }

    if fail {
        return Err((1, String::new()));
    }
    println!(
        "file-size: ok ({} files checked, limit {limit})",
        checked.len()
    );
    Ok(())
}
