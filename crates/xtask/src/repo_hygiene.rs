// crates/xtask/src/repo_hygiene.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure-Rust repository language/header hygiene (`check-repo`) and PII/token/dash
//! scrubber (`scrub`).

use std::fs;
use std::path::Path;

use crate::git::{git_scrub_files, git_tracked_files, is_git_work_tree, is_probably_binary};

const FORBIDDEN_SCRIPT_EXTS: &[&str] = &[
    "py", "sh", "bash", "zsh", "fish", "ps1", "bat", "cmd", "rb", "js", "mjs", "cjs", "ts",
];

fn is_allowlisted_non_rust(rel: &str) -> bool {
    rel.starts_with("dashboard/") || matches!(rel, "scripts/install.sh" | "scripts/install.ps1")
}

pub fn run_check_repo(root: &Path, args: &[String]) -> Result<(), (i32, String)> {
    let mut strict_rust_only = true;
    for arg in args {
        match arg.as_str() {
            "--strict-rust-only" => strict_rust_only = true,
            "--no-strict-rust-only" => strict_rust_only = false,
            "-h" | "--help" => {
                println!(
                    "usage: cargo xtask check-repo [--strict-rust-only|--no-strict-rust-only]"
                );
                return Ok(());
            }
            other => {
                return Err((2, format!("check-repo: unexpected argument: {other}")));
            }
        }
    }

    if !is_git_work_tree(root) {
        return Err((
            2,
            format!("check-repo: {} is not a git work tree", root.display()),
        ));
    }

    let tracked = git_tracked_files(root).map_err(|e| (2, format!("check-repo: {e}")))?;
    let mut violations = 0usize;

    for rel in &tracked {
        let lower = rel.to_ascii_lowercase();
        if lower.ends_with(".py") {
            eprintln!("FAIL: tracked Python file: {rel}");
            violations += 1;
            continue;
        }
        let full = root.join(rel);
        let Ok(meta) = fs::symlink_metadata(&full) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Ok(bytes) = fs::read(&full) else {
            continue;
        };
        if bytes.is_empty() || is_probably_binary(&bytes) {
            continue;
        }
        let first_end = bytes
            .iter()
            .position(|&b| b == b'\n')
            .unwrap_or(bytes.len());
        let first_line = String::from_utf8_lossy(&bytes[..first_end])
            .trim_end_matches('\r')
            .to_string();

        if first_line.starts_with("#!") && first_line.to_ascii_lowercase().contains("python") {
            eprintln!("FAIL: tracked file with Python shebang: {rel} ({first_line})");
            violations += 1;
            continue;
        }

        if rel.ends_with(".rs") {
            let expected = format!("// {rel}");
            if first_line != expected {
                eprintln!(
                    "FAIL: Rust file line-1 path header mismatch in {rel}: expected '{expected}', found '{first_line}'"
                );
                violations += 1;
            }
        }

        if strict_rust_only && !is_allowlisted_non_rust(rel) {
            let ext = Path::new(&lower)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            if FORBIDDEN_SCRIPT_EXTS.contains(&ext) {
                eprintln!("FAIL: non-Rust script/source outside allowlist: {rel}");
                violations += 1;
            } else if first_line.starts_with("#!") {
                eprintln!(
                    "FAIL: executable script shebang outside allowlist: {rel} ({first_line})"
                );
                violations += 1;
            }
        }
    }

    if violations > 0 {
        return Err((1, format!("check-repo: found {violations} violation(s)")));
    }
    println!(
        "check-repo: ok ({} tracked files checked, strict_rust_only={strict_rust_only})",
        tracked.len()
    );
    Ok(())
}

fn has_home_path(line: &str) -> bool {
    let bytes = line.as_bytes();
    for (prefix, allow_upper) in [(b"/home/" as &[u8], false), (b"/Users/", true)] {
        let mut start = 0;
        while let Some(pos) = line[start..].find(std::str::from_utf8(prefix).unwrap()) {
            let after = start + pos + prefix.len();
            if let Some(&ch) = bytes.get(after) {
                if ch.is_ascii_lowercase() || (allow_upper && ch.is_ascii_uppercase()) {
                    return true;
                }
            }
            start = after;
        }
    }
    false
}

fn has_private_ipv4(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let prev_is_num_or_dot = i > 0 && (bytes[i - 1].is_ascii_digit() || bytes[i - 1] == b'.');
        if !prev_is_num_or_dot && bytes[i].is_ascii_digit() {
            let mut p = i;
            let mut parsed = [0u32; 4];
            let mut valid = true;
            for (idx, slot) in parsed.iter_mut().enumerate() {
                let s = p;
                while p < bytes.len() && bytes[p].is_ascii_digit() {
                    p += 1;
                }
                if p == s || p - s > 3 {
                    valid = false;
                    break;
                }
                *slot = line[s..p].parse::<u32>().unwrap_or(999);
                if idx < 3 {
                    if p >= bytes.len() || bytes[p] != b'.' {
                        valid = false;
                        break;
                    }
                    p += 1;
                }
            }
            let next_is_num = p < bytes.len() && bytes[p].is_ascii_digit();
            if valid && !next_is_num {
                let is_priv = parsed[0] == 10
                    || (parsed[0] == 192 && parsed[1] == 168)
                    || (parsed[0] == 172 && (16..=31).contains(&parsed[1]));
                if is_priv {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

fn has_token_like(line: &str) -> bool {
    for prefix in ["sk-", "hf_", "ghp_"] {
        let mut start = 0;
        while let Some(pos) = line[start..].find(prefix) {
            let after = start + pos + prefix.len();
            let run = line[after..]
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric())
                .count();
            if run >= 20 {
                return true;
            }
            start = after;
        }
    }
    let mut start = 0;
    while let Some(pos) = line[start..].find("AKIA") {
        let after = start + pos + 4;
        let run = line[after..]
            .bytes()
            .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            .count();
        if run >= 16 {
            return true;
        }
        start = after;
    }
    false
}

pub fn run_scrub(root: &Path, args: &[String]) -> Result<(), (i32, String)> {
    if let Some(first) = args.first() {
        if matches!(first.as_str(), "-h" | "--help") {
            println!("usage: cargo xtask scrub");
            return Ok(());
        }
        return Err((2, format!("scrub: unexpected argument: {first}")));
    }

    let files = git_scrub_files(root).map_err(|e| (2, format!("scrub: {e}")))?;
    let mut extra_patterns = Vec::new();
    for extra_rel in ["scripts/scrub-extra.txt", ".scrub-extra.txt"] {
        let p = root.join(extra_rel);
        if let Ok(raw) = fs::read_to_string(p) {
            for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
                extra_patterns.push(line.to_string());
            }
        }
    }

    let mut home_hits = Vec::new();
    let mut ip_hits = Vec::new();
    let mut tok_hits = Vec::new();
    let mut dash_hits = Vec::new();
    let mut extra_hits: Vec<(String, Vec<String>)> = extra_patterns
        .iter()
        .map(|p| (p.clone(), Vec::new()))
        .collect();

    for rel in files {
        if matches!(
            rel.as_str(),
            "scripts/scrub-check.sh" | "crates/xtask/src/repo_hygiene.rs"
        ) {
            continue;
        }
        let full = root.join(&rel);
        let Ok(meta) = fs::symlink_metadata(&full) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Ok(bytes) = fs::read(&full) else {
            continue;
        };
        if bytes.is_empty() || is_probably_binary(&bytes) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            let lineno = idx + 1;
            if has_home_path(line) {
                home_hits.push(format!("{rel}:{lineno}:{line}"));
            }
            if has_private_ipv4(line) {
                ip_hits.push(format!("{rel}:{lineno}:{line}"));
            }
            if has_token_like(line) {
                tok_hits.push(format!("{rel}:{lineno}:{line}"));
            }
            if line.contains('\u{2014}') {
                dash_hits.push(format!("{rel}:{lineno}:{line}"));
            }
            for (pat, bucket) in &mut extra_hits {
                if line.contains(pat.as_str()) {
                    bucket.push(format!("{rel}:{lineno}:{line}"));
                }
            }
        }
    }

    let mut failed = false;
    let mut report = |label: &str, hits: &[String]| {
        if !hits.is_empty() {
            failed = true;
            println!("scrub: {label}");
            for h in hits {
                println!("{h}");
            }
        }
    };

    report("personal home path", &home_hits);
    report("private IP address", &ip_hits);
    report("token-like string", &tok_hits);
    report("em dash", &dash_hits);
    for (pat, hits) in &extra_hits {
        report(&format!("extra pattern: {pat}"), hits);
    }

    if failed {
        return Err((1, String::new()));
    }
    println!("scrub: clean");
    Ok(())
}
