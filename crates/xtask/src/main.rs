// crates/xtask/src/main.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure-Rust repository verification, release engineering, and preflight runner.

mod docs_sync;
mod file_size;
mod git;
mod homebrew;
mod interface_freeze;
mod notices;
mod playwright;
mod preflight;
mod repo_hygiene;
mod version;
mod wiki;

use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub fn repo_root() -> Result<PathBuf, String> {
    if let Ok(root) = env::var("LOCAILITY_ROOT") {
        let trimmed = root.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "xtask: cannot resolve workspace root from CARGO_MANIFEST_DIR".to_string())
}

fn print_help() {
    println!(
        "Usage: cargo xtask <COMMAND> [ARGS...]

Commands:
  bump-version             Bump or verify VERSION, Cargo.toml, and Cargo.lock
  check-version            Verify VERSION sync and monotonic semver increase against BASE
  check-file-size          Enforce per-file line limits and optional ratchet baseline
  check-repo               Enforce zero-Python / Rust-only policy and line-1 path headers
  scrub                    Fail if tracked/untracked files contain PII, private IPs, tokens, or em-dashes
  check-interface-freeze   Verify frozen public interfaces match docs/interface-contract.json
  check-docs-sync          Validate Markdown links, dashes, retired strings, and contract parity
  notices                  Generate or drift-check THIRD_PARTY_NOTICES.md and ATTRIBUTIONS.md
  render-homebrew-formula  Render or self-test Homebrew formula from SHA256SUMS
  sync-wiki                Validate docs/wiki/ and optionally push to GitHub Wiki
  playwright               Launch isolated open/auth gateways, seed SQLite, and run Playwright E2E
  preflight                Run all LocAIlity CI and release gates in one pass"
    );
}

fn dispatch(args: &[String]) -> Result<(), (i32, String)> {
    let Some(cmd) = args.first().map(String::as_str) else {
        print_help();
        return Ok(());
    };
    let rest = &args[1..];
    if matches!(cmd, "--help" | "-h" | "help") {
        print_help();
        return Ok(());
    }
    let root = repo_root().map_err(|e| (2, e))?;
    match cmd {
        "bump-version" => version::run_bump_version(&root, rest),
        "check-version" => version::run_check_version(&root, rest),
        "check-file-size" => file_size::run_check_file_size(&root, rest),
        "check-repo" => repo_hygiene::run_check_repo(&root, rest),
        "scrub" => repo_hygiene::run_scrub(&root, rest),
        "check-interface-freeze" => interface_freeze::run_check_interface_freeze(&root, rest),
        "check-docs-sync" => docs_sync::run_check_docs_sync(&root, rest),
        "notices" => notices::run_notices(&root, rest),
        "render-homebrew-formula" => homebrew::run_render_homebrew_formula(&root, rest),
        "sync-wiki" => wiki::run_sync_wiki(&root, rest),
        "playwright" => playwright::run_playwright(&root, rest),
        "preflight" => preflight::run_preflight(&root, rest),
        other => Err((
            2,
            format!("xtask: unknown subcommand '{other}' (try --help)"),
        )),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match dispatch(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err((code, msg)) => {
            if !msg.is_empty() {
                eprintln!("{msg}");
            }
            ExitCode::from(code.clamp(1, 255) as u8)
        }
    }
}
