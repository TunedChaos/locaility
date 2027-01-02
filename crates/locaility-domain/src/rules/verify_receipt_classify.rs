// crates/locaility-domain/src/rules/verify_receipt_classify.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Verification tier command classifier and recommended repository preflight
//! command resolver (`cargo xtask preflight` and legacy script compatibility).

use std::fs;
use std::path::Path;

use super::VerifyTier;
use crate::hooks::shell_split::{split_shell_segments, tokenize_unquoted};

fn strip_prefixes<'a>(mut tokens: &'a [&'a str]) -> &'a [&'a str] {
    while let Some(&first) = tokens.first() {
        if (first.contains('=') && !first.starts_with('-'))
            || matches!(first, "env" | "nice" | "time")
        {
            tokens = &tokens[1..];
            continue;
        }
        break;
    }
    tokens
}

pub(super) fn is_shell_c_flag(tok: &str) -> bool {
    tok.starts_with('-') && !tok.starts_with("--") && tok[1..].ends_with('c')
}

pub(super) fn has_preflight_gate(repo_root: &Path) -> bool {
    repo_root.join("crates/xtask/Cargo.toml").is_file()
        || repo_root.join("scripts/release-preflight.sh").is_file()
}

fn classify_xtask_subcommand(tokens: &[&str]) -> Option<VerifyTier> {
    if tokens.contains(&"preflight") {
        return Some(preflight_tier(tokens));
    }
    if tokens.iter().any(|t| {
        matches!(
            *t,
            "playwright"
                | "check-repo"
                | "check-file-size"
                | "check-version"
                | "check-interface-freeze"
                | "check-docs-sync"
                | "scrub"
                | "notices"
                | "render-homebrew-formula"
                | "sync-wiki"
        )
    }) {
        return Some(VerifyTier::Incremental);
    }
    None
}

fn classify_segment(tokens: &[&str], has_preflight: bool) -> Option<VerifyTier> {
    let tokens = strip_prefixes(tokens);
    let &raw_bin = tokens.first()?;
    if tokens
        .iter()
        .any(|t| matches!(*t, "--help" | "-h" | "--version" | "-V" | "--dry-run"))
    {
        return None;
    }
    let bin = raw_bin.rsplit(['/', '\\']).next().unwrap_or(raw_bin);
    if matches!(bin, "sh" | "bash" | "sh.exe" | "bash.exe") {
        if let Some(pos) = tokens.iter().position(|t| is_shell_c_flag(t)) {
            if let Some(inner) = tokens.get(pos + 1) {
                return classify_shell_str(inner, has_preflight);
            }
        }
        if let Some(script) = tokens.get(1) {
            let sbin = script.rsplit(['/', '\\']).next().unwrap_or(script);
            if sbin == "release-preflight.sh" {
                return Some(preflight_tier(&tokens[1..]));
            }
            if sbin == "run-dashboard-playwright.sh" {
                return Some(VerifyTier::Incremental);
            }
        }
    }
    if bin == "release-preflight.sh" {
        return Some(preflight_tier(tokens));
    }
    if bin == "run-dashboard-playwright.sh" {
        return Some(VerifyTier::Incremental);
    }
    if matches!(bin, "xtask" | "xtask.exe") {
        return classify_xtask_subcommand(&tokens[1..]);
    }

    let sub = tokens.get(1).copied().unwrap_or("");
    if matches!(bin, "cargo" | "cargo.exe") {
        if sub == "xtask" {
            return classify_xtask_subcommand(&tokens[2..]);
        }
        if sub == "run"
            && tokens
                .windows(2)
                .any(|w| matches!(w[0], "--package" | "-p") && w[1] == "xtask")
        {
            return classify_xtask_subcommand(&tokens[2..]);
        }
    }

    let is_test = match bin {
        "cargo" | "cargo.exe" => matches!(sub, "test" | "nextest"),
        "cargo-nextest" | "pytest" => true,
        "node" | "node.exe" => tokens.contains(&"--test"),
        "npm" | "pnpm" | "yarn" | "bun" => {
            tokens.contains(&"test")
                || tokens
                    .windows(2)
                    .any(|w| w[0] == "run" && matches!(w[1], "test" | "build:check" | "verify"))
        }
        "go" | "go.exe" => sub == "test",
        "mvn" => matches!(sub, "test" | "verify"),
        "gradle" | "gradlew" => matches!(sub, "test" | "check"),
        "just" | "make" => matches!(sub, "test" | "check" | "verify"),
        _ => false,
    };
    if is_test {
        return Some(if has_preflight {
            VerifyTier::Incremental
        } else {
            VerifyTier::FullPreflight
        });
    }

    let is_compile_or_lint = match bin {
        "cargo" | "cargo.exe" => matches!(sub, "check" | "clippy" | "build"),
        "npm" | "pnpm" | "yarn" | "bun" => {
            matches!(sub, "check" | "lint" | "build" | "typecheck")
                || tokens.windows(2).any(|w| {
                    w[0] == "run"
                        && matches!(w[1], "check" | "lint" | "build" | "typecheck" | "validate")
                })
        }
        "go" | "go.exe" => sub == "build",
        "tsc" | "svelte-check" | "golangci-lint" => true,
        _ => false,
    };
    is_compile_or_lint.then_some(VerifyTier::Incremental)
}

fn preflight_tier(tokens: &[&str]) -> VerifyTier {
    let skipped = tokens
        .iter()
        .any(|t| matches!(*t, "--skip-cargo-test" | "--skip-release-build"));
    if skipped {
        VerifyTier::Incremental
    } else {
        VerifyTier::FullPreflight
    }
}

pub fn classify_shell_str(raw: &str, has_preflight: bool) -> Option<VerifyTier> {
    let mut best: Option<VerifyTier> = None;
    for seg in split_shell_segments(raw) {
        let owned = tokenize_unquoted(seg);
        let toks: Vec<&str> = owned.iter().map(String::as_str).collect();
        if let Some(t) = classify_segment(&toks, has_preflight) {
            best = Some(best.map_or(t, |cur| cur.max(t)));
        }
    }
    best
}

pub fn classify_verify_command(cmd: &[String], repo_root: &Path) -> Option<VerifyTier> {
    if cmd.is_empty() {
        return None;
    }
    let has_pf = has_preflight_gate(repo_root);
    let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
    classify_segment(&refs, has_pf)
}

pub fn recommended_verify_command(repo_root: &Path) -> String {
    if repo_root.join("crates/xtask/Cargo.toml").is_file() {
        return "cargo xtask preflight --base origin/main".to_string();
    }
    if repo_root.join("scripts/release-preflight.sh").is_file() {
        return "./scripts/release-preflight.sh --base origin/main".to_string();
    }
    let pkg_path = repo_root.join("package.json");
    if pkg_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&pkg_path) {
            if raw.contains("\"build:check\"") && raw.contains("\"validate\"") {
                return "sh -c \"npm run validate && npm test && npm run build:check\"".to_string();
            }
        }
        return "npm test".to_string();
    }
    if repo_root.join("Cargo.toml").is_file() {
        return "cargo test --locked".to_string();
    }
    if repo_root.join("gateway/Cargo.toml").is_file() {
        return "cargo test --manifest-path gateway/Cargo.toml --locked".to_string();
    }
    if repo_root.join("go.mod").is_file() {
        return "go test ./...".to_string();
    }
    "cargo test".to_string()
}
