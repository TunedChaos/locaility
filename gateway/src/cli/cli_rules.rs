// gateway/src/cli/cli_rules.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `locaility rules list | check | audit | install | remove` subcommand and
//! role-aware rule file writer (issues #64 and #12).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::cli_kit::{
    is_detected, load_config_json, load_platforms, platform_role, render_rules_for, rule_target,
    rules_text_for_platform, saved_rules_choice, select_platforms, take_opt_val, PlatformEntry,
};
use crate::rules;

pub(crate) fn rule_backup_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("backups").join("rules")
}

pub(crate) fn cmd_rules(argv: &[String], state_dir: &Path) -> i32 {
    let Some(action) = argv.first().map(String::as_str) else {
        eprintln!("locaility rules: expected list | check | audit | install | remove");
        return 2;
    };
    if action == "audit" {
        return crate::rules_audit::cmd_rules_audit(&argv[1..], state_dir);
    }
    let mut platforms = Vec::new();
    let mut worker_platforms = Vec::new();
    let mut exclude_platforms = Vec::new();
    let mut all = false;
    let mut project: Option<PathBuf> = None;
    let mut level_arg: Option<&'static str> = None;
    let mut rounds_arg: Option<usize> = None;
    let mut send_backs_arg: Option<usize> = None;
    let mut as_json = false;
    let mut dry_run = false;

    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => platforms.push(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--worker-platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => worker_platforms.push(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--exclude-platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => exclude_platforms.push(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--project" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => project = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--iteration-level" => {
                let res =
                    take_opt_val(argv, &mut i, inline, k).and_then(|v| rules::normalize_level(&v));
                match res {
                    Ok(l) => level_arg = Some(l),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return 2;
                    }
                }
            }
            "--max-rounds" => {
                let res = take_opt_val(argv, &mut i, inline, k).and_then(|v| {
                    v.parse::<usize>()
                        .ok()
                        .filter(|&n| n >= 1)
                        .ok_or_else(|| format!("--max-rounds must be a positive integer, got {v}"))
                });
                match res {
                    Ok(n) => rounds_arg = Some(n),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return 2;
                    }
                }
            }
            "--max-send-backs" => {
                let res = take_opt_val(argv, &mut i, inline, k).and_then(|v| {
                    v.parse::<usize>()
                        .map_err(|_| format!("--max-send-backs must be >= 0, got {v}"))
                });
                match res {
                    Ok(n) => send_backs_arg = Some(n),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return 2;
                    }
                }
            }
            "--all" => all = true,
            "--json" => as_json = true,
            "--dry-run" => dry_run = true,
            other => {
                eprintln!("locaility rules: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }

    let all_plats = match load_platforms(state_dir) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    if action == "list" {
        for p in &all_plats {
            println!(
                "{:<12} {:<9} {:<46} {}",
                p.id,
                if is_detected(p) { "detected" } else { "-" },
                p.target.as_deref().unwrap_or("(project only)"),
                p.name
            );
        }
        return 0;
    }
    let selected = match select_platforms(all_plats, &platforms, all) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    let (saved_level, saved_rounds, saved_send_backs) = saved_rules_choice(state_dir);
    let level = level_arg.unwrap_or(saved_level);
    let rounds = rounds_arg.unwrap_or(saved_rounds);
    let send_backs = send_backs_arg.unwrap_or(saved_send_backs);
    let text = match render_rules_for(state_dir, level, rounds, send_backs) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };

    let cfg = load_config_json(state_dir);
    match action {
        "check" => {
            let mut entries = Vec::new();
            let mut stale = Vec::new();
            let mut seen_targets: BTreeSet<PathBuf> = BTreeSet::new();
            for p in &selected {
                let Some((target, fmt)) = rule_target(p, project.as_deref()) else {
                    let note = p.notes.as_deref().unwrap_or("no global file");
                    entries.push(
                        json!({"id": p.id, "target": Value::Null, "status": "skip", "notes": note}),
                    );
                    if !as_json {
                        println!("  skip    {:<12} {note}", p.id);
                    }
                    continue;
                };
                if project.is_some() && !seen_targets.insert(target.clone()) {
                    continue;
                }
                let Some((role, expected_text)) =
                    rules_text_for_platform(p, &text, &cfg, &worker_platforms, &exclude_platforms)
                else {
                    let note = "skipped by role profile";
                    entries.push(json!({
                        "id": p.id,
                        "target": target.display().to_string(),
                        "status": "skip",
                        "role": platform_role(p, &cfg, &worker_platforms, &exclude_platforms),
                        "notes": note,
                    }));
                    if !as_json {
                        println!("  skip    {:<12} {note}", p.id);
                    }
                    continue;
                };
                let (status, err_msg) =
                    match rules::write_target(&target, expected_text, &fmt, true) {
                        Ok(res) => match res.action.as_str() {
                            "unchanged" => ("ok", None),
                            "create" => ("missing", None),
                            "update" => ("stale", None),
                            _ => ("stale", None),
                        },
                        Err(e) => ("error", Some(e)),
                    };
                let mut entry = json!({
                    "id": p.id,
                    "role": role,
                    "target": target.display().to_string(),
                    "status": status,
                });
                if let Some(e) = &err_msg {
                    entry["error"] = Value::String(e.clone());
                }
                if status != "ok" {
                    stale.push(entry.clone());
                }
                entries.push(entry);
                if !as_json {
                    let extra = err_msg.map(|e| format!(" ({e})")).unwrap_or_default();
                    println!("  {status:<7} {:<12} {}{extra}", p.id, target.display());
                }
            }
            let ok = stale.is_empty();
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": ok,
                        "level": level,
                        "max_rounds": rounds,
                        "max_send_backs": send_backs,
                        "stale": stale,
                        "results": entries,
                    }))
                    .unwrap_or_default()
                );
            } else if ok {
                let checked = entries.iter().filter(|e| e["status"] != "skip").count();
                println!(
                    "all {checked} rule file(s) up to date (level: {level}, max_rounds: {rounds}, max_send_backs: {send_backs})"
                );
            } else {
                println!(
                    "{} rule file(s) need updating; run: locaility rules install",
                    stale.len()
                );
            }
            if ok {
                0
            } else {
                1
            }
        }
        "install" => {
            let backup_dir = rule_backup_dir(state_dir);
            write_rules_list_with_roles(
                &selected,
                &text,
                project.as_deref(),
                dry_run,
                &cfg,
                &worker_platforms,
                &exclude_platforms,
                Some(&backup_dir),
            );
            if dry_run {
                println!("(dry run: nothing was written)");
            }
            0
        }
        "remove" => {
            let backup_dir = rule_backup_dir(state_dir);
            let mut seen_targets: BTreeSet<PathBuf> = BTreeSet::new();
            for p in &selected {
                let Some((target, _)) = rule_target(p, project.as_deref()) else {
                    continue;
                };
                if project.is_some() && !seen_targets.insert(target.clone()) {
                    continue;
                }
                if !target.exists() {
                    continue;
                }
                match rules::remove_target_with_backup_dir(&target, dry_run, Some(&backup_dir)) {
                    Ok(res) => {
                        let verb = if dry_run && res.action != "unchanged" {
                            format!("would {}", res.action)
                        } else {
                            res.action
                        };
                        println!("  {verb:<9} {:<12} {}", p.id, target.display());
                    }
                    Err(e) => eprintln!("  ERROR {:<12} {}: {e}", p.id, target.display()),
                }
            }
            if dry_run {
                println!("(dry run: nothing was written)");
            }
            0
        }
        other => {
            eprintln!("locaility rules: unknown action {other}");
            2
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_rules_list_with_roles(
    plats: &[PlatformEntry],
    text: &str,
    project: Option<&Path>,
    dry_run: bool,
    cfg: &Value,
    cli_workers: &[String],
    cli_excludes: &[String],
    backup_dir: Option<&Path>,
) {
    let mut seen_targets: BTreeSet<PathBuf> = BTreeSet::new();
    for p in plats {
        let Some((target, fmt)) = rule_target(p, project) else {
            println!(
                "  skip  {:<12} {}",
                p.id,
                p.notes.as_deref().unwrap_or("no global file")
            );
            continue;
        };
        if project.is_some() && !seen_targets.insert(target.clone()) {
            continue;
        }
        let Some((role, rendered)) =
            rules_text_for_platform(p, text, cfg, cli_workers, cli_excludes)
        else {
            println!(
                "  skip  {:<12} role={} (orchestrator rules skipped)",
                p.id,
                platform_role(p, cfg, cli_workers, cli_excludes)
            );
            continue;
        };
        match rules::write_target_with_backup_dir(&target, rendered, &fmt, dry_run, backup_dir) {
            Ok(res) => {
                let verb = if dry_run && res.action != "unchanged" {
                    format!("would {}", res.action)
                } else {
                    res.action
                };
                let bak = res
                    .backup
                    .map(|b| format!("  backup: {b}"))
                    .unwrap_or_default();
                let role_note = if role == "worker" { " [worker]" } else { "" };
                println!("  {verb:<9} {:<12} {}{role_note}{bak}", p.id, res.path);
                if p.id == "aider" {
                    if let Some(t) = p.target.as_deref() {
                        println!("            add to ~/.aider.conf.yml:  read: [{t}]");
                    }
                }
            }
            Err(e) => eprintln!("  ERROR {:<12} {}: {e}", p.id, target.display()),
        }
    }
}

#[cfg(test)]
#[path = "cli_rules_audit_tests.rs"]
mod rules_audit_tests;
