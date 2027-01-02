// crates/locaility-domain/src/harness/migrate.rs
//! `locaility harness migrate`: capability-aware selective migration of rules,
//! skills, MCP servers, and custom agents from other agent platforms into the
//! selected harness. The scan (migrate_scan.rs + migrate_sources.rs) is
//! read-only and sanitized; the apply step (migrate_apply.rs + migrate_mcp.rs)
//! filters by harness capabilities, backs up every existing file before
//! writing, and degrades to a dry run when no terminal and no --yes.

use std::io::IsTerminal;
use std::path::Path;

use serde_json::{json, Value};

use crate::cli_install::prompt_line;
use crate::cli_kit::load_config_json;

use super::migrate_apply::{apply_inventory, ApplyOptions};
use super::migrate_scan::{scan_inventory, ScanInventory, SOURCE_PLATFORMS};
use super::{find_entry, HarnessEntry};

const CATEGORIES: &[&str] = &["rules", "skills", "mcp", "agents"];

const USAGE: &str = "usage: locaility harness migrate [options]

  --to ID              target harness (default: the harness saved in config.json)
  --from PLATFORM      only scan this source platform (repeatable)
  --only CATEGORY      only migrate this category: rules|skills|mcp|agents (repeatable)
  --copy-skills        copy skill directories instead of symlinking them
  --dry-run            show what would happen; write nothing
  --yes                apply without prompting
  --json               print the result as JSON (implies --dry-run without --yes)
  -h | --help | help   show this help

Source platforms: claude, codex, gemini, cursor, windsurf, cline, roo, zed,
grok, shared-agents. Secret-looking env values are never copied: only their
var names and warnings are recorded. Existing files are backed up as
.locaility-bak-<stamp> before any write.";

#[derive(Default)]
struct MigrateArgs {
    to: Option<String>,
    from: Vec<String>,
    only: Vec<String>,
    copy_skills: bool,
    dry_run: bool,
    yes: bool,
    json: bool,
}

fn take_value(argv: &[String], i: usize, flag: &str) -> Result<String, String> {
    argv.get(i)
        .cloned()
        .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))
}

fn parse_args(argv: &[String]) -> Result<MigrateArgs, String> {
    let mut args = MigrateArgs::default();
    let mut i = 1;
    while i < argv.len() {
        let flag = argv[i].as_str();
        match flag {
            "--to" => {
                i += 1;
                args.to = Some(take_value(argv, i, "--to")?);
            }
            "--from" => {
                i += 1;
                args.from.push(take_value(argv, i, "--from")?);
            }
            "--only" => {
                i += 1;
                args.only.push(take_value(argv, i, "--only")?);
            }
            "--copy-skills" => args.copy_skills = true,
            "--dry-run" => args.dry_run = true,
            "--yes" => args.yes = true,
            "--json" => args.json = true,
            other => return Err(format!("unknown option '{other}'\n{USAGE}")),
        }
        i += 1;
    }
    Ok(args)
}

fn validate(args: &MigrateArgs) -> Result<(), String> {
    for o in &args.only {
        if !CATEGORIES.contains(&o.as_str()) {
            return Err(format!(
                "unknown --only category '{o}' (valid: {})",
                CATEGORIES.join(", ")
            ));
        }
    }
    for f in &args.from {
        if !SOURCE_PLATFORMS.contains(&f.as_str()) {
            return Err(format!(
                "unknown --from platform '{f}' (valid: {})",
                SOURCE_PLATFORMS.join(", ")
            ));
        }
    }
    Ok(())
}

fn resolve_target(
    args: &MigrateArgs,
    entries: &[HarnessEntry],
    state_dir: &Path,
) -> Result<String, String> {
    if let Some(id) = &args.to {
        return Ok(id.clone());
    }
    let cfg = load_config_json(state_dir);
    cfg.pointer("/harness/id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| {
            "no --to ID given and no harness saved; run 'locaility harness select <id>' first"
                .to_string()
        })
        .and_then(|id| {
            find_entry(entries, &id)
                .map(|e| e.id.clone())
                .map_err(|e| e.to_string())
        })
}

fn uniq_sorted(values: impl Iterator<Item = String>) -> Vec<String> {
    let mut v: Vec<String> = values.collect();
    v.sort();
    v.dedup();
    v
}

fn join_or_none(items: &[String]) -> String {
    if items.is_empty() {
        "no sources".to_string()
    } else {
        items.join(", ")
    }
}

fn print_scan_summary(target: &str, inv: &ScanInventory) {
    println!("== Migration scan -> {target}");
    let rules = uniq_sorted(inv.rules.iter().map(|r| r.source.clone()));
    println!(
        "  rules:   {} file(s) from {}",
        inv.rules.len(),
        join_or_none(&rules)
    );
    let skills = uniq_sorted(inv.skills.iter().map(|s| s.source.clone()));
    println!(
        "  skills:  {} from {}",
        inv.skills.len(),
        join_or_none(&skills)
    );
    let servers = uniq_sorted(inv.mcp.iter().map(|m| format!("{} ({})", m.name, m.source)));
    println!(
        "  mcp:     {} server(s) [{}]",
        inv.mcp.len(),
        servers.join(", ")
    );
    let agents = uniq_sorted(
        inv.agents
            .iter()
            .map(|a| format!("{} ({})", a.name, a.source)),
    );
    println!("  agents:  {} [{}]", inv.agents.len(), agents.join(", "));
    for w in &inv.warnings {
        println!("  warning: {w}");
    }
}

fn parse_category_answer(answer: &str) -> Result<Option<Vec<String>>, String> {
    let a = answer.trim();
    if a.eq_ignore_ascii_case("skip") {
        return Ok(None);
    }
    if a.is_empty() || a.eq_ignore_ascii_case("all") {
        return Ok(Some(vec![]));
    }
    let sel: Vec<String> = a
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    for o in &sel {
        if !CATEGORIES.contains(&o.as_str()) {
            return Err(format!(
                "unknown category '{o}' (valid: {})",
                CATEGORIES.join(", ")
            ));
        }
    }
    Ok(Some(sel))
}

pub fn cmd_migrate(argv: &[String], entries: &[HarnessEntry], state_dir: &Path) -> i32 {
    if argv
        .iter()
        .any(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        println!("{USAGE}");
        return 0;
    }
    let args = match parse_args(argv) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    if let Err(e) = validate(&args) {
        eprintln!("locaility: {e}");
        return 2;
    }
    let target_id = match resolve_target(&args, entries, state_dir) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    let entry = match find_entry(entries, &target_id) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    let mut dry_run = args.dry_run || (args.json && !args.yes);
    if !args.yes && !dry_run && !std::io::stdin().is_terminal() {
        println!("(no terminal and no --yes: running as --dry-run; re-run with --yes to apply)");
        dry_run = true;
    }
    let inv = scan_inventory(&entry.id, &args.from);
    if inv.rules.is_empty() && inv.skills.is_empty() && inv.mcp.is_empty() && inv.agents.is_empty()
    {
        println!("nothing to migrate: no rules, skills, MCP servers, or agents found on the source platforms");
        return 0;
    }
    if !args.json {
        print_scan_summary(&entry.id, &inv);
    }
    // Interactive category choice only when nothing was already pinned.
    let mut only = args.only.clone();
    if only.is_empty() && std::io::stdin().is_terminal() && !args.yes && !dry_run && !args.json {
        let answer = prompt_line("Migrate categories (all / comma-list / skip)", "all");
        match parse_category_answer(&answer) {
            Ok(None) => {
                println!("  skipped; nothing was migrated");
                return 0;
            }
            Ok(Some(sel)) => only = sel,
            Err(e) => {
                eprintln!("locaility: {e}");
                return 2;
            }
        }
    }
    let opts = ApplyOptions {
        copy_skills: args.copy_skills,
        dry_run,
        only: &only,
    };
    let report = match apply_inventory(&inv, entry, &opts) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    if !dry_run {
        crate::setup::mark_saved_status(state_dir, "harness_migrate", "configured");
    }
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "target": entry.id,
                "dry_run": dry_run,
                "found": {
                    "rules": inv.rules.len(),
                    "skills": inv.skills.len(),
                    "mcp": inv.mcp.len(),
                    "agents": inv.agents.len(),
                },
                "actions": report.actions,
                "skipped_categories": report.skipped_categories,
                "warnings": report.warnings,
            }))
            .unwrap_or_default()
        );
        return 0;
    }
    for action in &report.actions {
        println!("  {action}");
    }
    if !report.skipped_categories.is_empty() {
        println!(
            "  skipped categories ({} cannot take): {}",
            entry.id,
            report.skipped_categories.join(", ")
        );
    }
    for w in &report.warnings {
        println!("  warning: {w}");
    }
    if dry_run {
        println!("(dry run: nothing was written)");
    }
    0
}
