// crates/locaility-domain/src/rules/rules_audit_cli.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! CLI entry point and terminal/JSON formatting for `locaility rules audit`.

use std::path::{Path, PathBuf};

use serde_json::json;

use super::{audit_rules, prune_legacy_backups, AuditOpts, AUDIT_USAGE};
use crate::cli_kit::take_opt_val;

pub fn cmd_rules_audit(argv: &[String], state_dir: &Path) -> i32 {
    let mut opts = AuditOpts::default();
    let mut as_json = false;
    let mut prune_backups = false;
    let mut dry_run = false;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "-h" | "--help" | "help" => {
                println!("{AUDIT_USAGE}");
                return 0;
            }
            "--json" => as_json = true,
            "--all" => opts.all = true,
            "--prune-backups" => prune_backups = true,
            "--dry-run" => dry_run = true,
            "--platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => opts.platforms.push(v),
                Err(e) => {
                    eprintln!("locaility rules audit: {e}");
                    return 2;
                }
            },
            "--project" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => opts.project = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("locaility rules audit: {e}");
                    return 2;
                }
            },
            "--max-lines" => match take_opt_val(argv, &mut i, inline, k)
                .and_then(|v| v.parse::<usize>().map_err(|_| "bad --max-lines".into()))
            {
                Ok(n) => opts.max_lines = Some(n),
                Err(e) => {
                    eprintln!("locaility rules audit: {e}");
                    return 2;
                }
            },
            "--max-bytes" => match take_opt_val(argv, &mut i, inline, k)
                .and_then(|v| v.parse::<usize>().map_err(|_| "bad --max-bytes".into()))
            {
                Ok(n) => opts.max_bytes = Some(n),
                Err(e) => {
                    eprintln!("locaility rules audit: {e}");
                    return 2;
                }
            },
            other => {
                eprintln!("locaility rules audit: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }

    let report = match audit_rules(state_dir, &opts) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("locaility rules audit: {e}");
            return 2;
        }
    };

    if prune_backups {
        let (paths, errors) = prune_legacy_backups(&report, dry_run);
        if dry_run {
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "dry_run": true,
                        "would_prune": paths,
                        "pruned": [],
                        "report": report,
                    }))
                    .unwrap_or_default()
                );
                return 0;
            }
            for p in &paths {
                println!("  would remove {p}");
            }
            println!(
                "dry run: would remove {} legacy LocAIlity backup file(s) (no files were modified)",
                paths.len()
            );
            return 0;
        }
        let post = match audit_rules(state_dir, &opts) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("locaility rules audit: {e}");
                return 2;
            }
        };
        let ok = post.ok && errors.is_empty();
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": ok,
                    "dry_run": false,
                    "pruned": paths,
                    "errors": errors,
                    "report": post,
                }))
                .unwrap_or_default()
            );
            return if ok { 0 } else { 1 };
        }
        println!("pruned {} legacy LocAIlity backup file(s)", paths.len());
        for err in &errors {
            eprintln!("  error: {err}");
        }
        if post.findings.is_empty() && errors.is_empty() {
            println!(
                "rules audit clean: {} platform(s) checked, 0 warnings",
                post.platforms.len()
            );
            return 0;
        }
        if !post.findings.is_empty() {
            println!("\nRemaining warnings ({}):", post.findings.len());
            for f in &post.findings {
                println!("  [{}] {}: {}", f.code, f.platform, f.message);
            }
        }
        return 1;
    }

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!(report)).unwrap_or_default()
        );
        return if report.ok { 0 } else { 1 };
    }

    for p in &report.platforms {
        let target_s = p.target.as_deref().unwrap_or("(project only)");
        let state = if !p.exists {
            "missing".to_string()
        } else {
            format!("{} lines, {} bytes", p.lines, p.bytes)
        };
        let status = if p.warnings == 0 { "ok" } else { "warn" };
        println!(
            "  {status:<5} {:<12} [{:<12}] {:<24} {target_s}",
            p.id, p.role, state
        );
    }
    if report.findings.is_empty() {
        println!(
            "rules audit clean: {} platform(s) checked, 0 warnings",
            report.platforms.len()
        );
        return 0;
    }
    println!("\nWarnings ({}):", report.findings.len());
    for f in &report.findings {
        println!("  [{}] {}: {}", f.code, f.platform, f.message);
    }
    println!("(read-only audit: no files were modified)");
    1
}
