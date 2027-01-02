// crates/locaility-domain/src/harness/cli_portability.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `locaility harness audit` and `locaility harness skills` CLI subcommands,
//! split out of `cli_ext.rs` to keep every module under the 750-line cap.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::cli_kit::take_opt_val;
use crate::runtime;

use super::cli::confirm;
use super::portability::{
    audit_project_portability, install_external_skills_from_source, remove_external_skills,
    EXTERNAL_MIT_SKILLS, UPSTREAM_SKILLS_LICENSE, UPSTREAM_SKILLS_REPO,
};
use super::prereqs::ensure_prereqs_cli;

pub(super) fn cmd_audit(argv: &[String], state_dir: &Path) -> i32 {
    let mut project_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut init_bridges = false;
    let mut dry_run = false;
    let mut as_json = false;
    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--project" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => project_dir = PathBuf::from(v),
                Err(e) => {
                    eprintln!("locaility harness audit: {e}");
                    return 2;
                }
            },
            "--init-bridges" => init_bridges = true,
            "--dry-run" => dry_run = true,
            "--json" => as_json = true,
            other => {
                eprintln!("locaility harness audit: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }
    match audit_project_portability(state_dir, &project_dir, init_bridges, dry_run) {
        Ok(rep) => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
            } else {
                println!(
                    "== Walk-Away Portability Audit ({}) -> {}/100",
                    rep.project_dir, rep.portability_score
                );
                for f in &rep.instruction_files {
                    if f.exists {
                        println!("  file {:<18} {} bytes", f.rel_path, f.bytes);
                    }
                }
                for w in &rep.truncation_warnings {
                    println!("  WARNING: {w}");
                }
                for b in &rep.bridge_actions {
                    println!("  bridge {:<14} {}", b.action, b.path);
                }
            }
            0
        }
        Err(e) => {
            eprintln!("locaility harness audit: {e}");
            2
        }
    }
}

pub(super) fn cmd_skills(argv: &[String]) -> i32 {
    let Some(action) = argv.get(1).map(String::as_str) else {
        eprintln!("usage: locaility harness skills <list|install|remove> [NAMES|--all] [--target DIR] [--install-prereqs] [--yes] [--dry-run] [--json]");
        return 2;
    };
    let mut names = Vec::new();
    let mut all = false;
    let mut target = runtime::expand_home("~/.agents/skills");
    let mut install_prereqs = false;
    let mut yes = false;
    let mut dry_run = false;
    let mut as_json = false;
    let mut i = 2;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--all" => all = true,
            "--target" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => target = runtime::expand_home(&v),
                Err(e) => {
                    eprintln!("locaility harness skills: {e}");
                    return 2;
                }
            },
            "--install-prereqs" => install_prereqs = true,
            "--yes" => yes = true,
            "--dry-run" => dry_run = true,
            "--json" => as_json = true,
            s if s.starts_with('-') => {
                eprintln!("locaility harness skills: unknown option {s}");
                return 2;
            }
            s => {
                for tok in s.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                    names.push(tok.to_string());
                }
            }
        }
        i += 1;
    }
    if all {
        names = EXTERNAL_MIT_SKILLS
            .iter()
            .map(|s| s.name.to_string())
            .collect();
    }

    match action {
        "list" => {
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "source_repo": UPSTREAM_SKILLS_REPO,
                        "license": UPSTREAM_SKILLS_LICENSE,
                        "skills": EXTERNAL_MIT_SKILLS,
                    }))
                    .unwrap_or_default()
                );
            } else {
                println!("== External MIT Skills ({UPSTREAM_SKILLS_REPO})");
                for s in EXTERNAL_MIT_SKILLS {
                    println!("  {:<22} {}", s.name, s.summary);
                }
            }
            0
        }
        "install" => {
            if let Err(e) = ensure_prereqs_cli(
                Some("external-mit-skills"),
                &["python3".into(), "curl".into()],
                install_prereqs,
                dry_run,
            ) {
                eprintln!("locaility harness skills: {e}");
                return 2;
            }
            let approved = dry_run
                || yes
                || confirm(&format!(
                    "Install {} MIT skill(s) from {UPSTREAM_SKILLS_REPO} into {}?",
                    names.len(),
                    target.display()
                ));
            match install_external_skills_from_source(&names, &target, None, approved, dry_run) {
                Ok(res) => {
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                    } else {
                        for r in &res {
                            println!("  {:<14} {:<22} {}", r.action, r.name, r.path);
                        }
                    }
                    0
                }
                Err(e) => {
                    eprintln!("locaility harness skills: {e}");
                    2
                }
            }
        }
        "remove" => match remove_external_skills(&names, &target, dry_run) {
            Ok(res) => {
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                } else {
                    for r in &res {
                        println!("  {:<14} {:<22} {}", r.action, r.name, r.path);
                    }
                }
                0
            }
            Err(e) => {
                eprintln!("locaility harness skills: {e}");
                2
            }
        },
        other => {
            eprintln!("locaility harness skills: expected list | install | remove (got '{other}')");
            2
        }
    }
}
