// gateway/src/harness/cli.rs
//! CLI subcommands for `locaility harness` (`list`, `select`, `sync-models`,
//! plus extended advisor, prereqs, runner, test-drive, audit, skills, and intel
//! commands in `cli_ext.rs`) and shared prompt/install helpers.

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

use crate::cli_kit::{load_config_json, take_opt_val};
use crate::kit;
use crate::version;

use super::cli_ext;
use super::intel_sync::load_verified_harness_intel;
use super::mcp_clients;
use super::prereqs;
use super::recommend;
use super::wire;
use super::{
    cmd_migrate, detect_all, find_entry, find_graveyard_match, is_valid_auto_selector,
    load_catalog, load_harness_config_block, load_harnesses, save_selection, DetectedHarness,
    HarnessEntry, HarnessTier,
};

const USAGE: &str = "usage: locaility harness <command> [options]

Commands:
  list [--all] [--tier TIER] [--installed] [--json]
                                             show the 44-harness catalog and detection
  recommend [--need TEXT] [--autonomy LVL] [--open-source-only] [--low-ram] [--json]
                                             hardware-paired multi-axis harness advisor
  compare <id1> <id2> [id3] [id4] [--json]   side-by-side rubric and graveyard comparison
  prereqs [ID] [--install] [--dry-run] [--json]
                                             inspect or install prerequisite runtimes
  select <id|auto|--guided> [--install] [--install-prereqs] [--exclude IDS] [--dry-run]
                                             save a harness (or hands-off auto mode) and wire it
  sync-models [--harness ID] [--installed] [--dry-run]
                                             refresh gateway models across wired harness configs
  run [--harness ID|auto] [--model M|auto] [--read-only] [--dry-run] [--json] [--] <PROMPT>
                                             execute a prompt safely with cross-harness failover
  test-drive <id1,id2> [--model M] [--prompt P|--mine-commits N] [--verify-cmd CMD]
                                             empirical isolated-worktree pairing benchmark
  audit [--project DIR] [--init-bridges] [--dry-run] [--json]
                                             One-AGENTS.md walk-away portability audit
  skills <list|install|remove> [NAMES|--all] [--yes] [--dry-run] [--json]
                                             manage optional external MIT skills in ~/.agents/skills
  intel <sync|whats-new|status> [--offline] [--json]
                                             manage weekly remote harness & model intelligence caches
  mcp <check|install|remove> [--advisor] [options]
                                             wire/verify locaility or advisor MCP across clients
  migrate [--to ID] [--from PLATFORM] [--only CAT] [--copy-skills]
          [--dry-run] [--yes] [--json]       migrate rules/skills/MCP/agents into a harness
  help | -h | --help                         show this help

select never downloads anything by itself: pass --install-prereqs and --install
to approve runtime prerequisites and harness installation in two explicit stages.";

/// Run a harness install command through the system shell. Only called after
/// explicit consent (interactive prompt or --install-harness / --install).
pub(super) fn run_install_cmd(cmd: &str) -> Result<(), String> {
    println!("  running: {cmd}");
    let out = if cfg!(windows) {
        Command::new("cmd").args(["/C", cmd]).output()
    } else {
        Command::new("sh").args(["-c", cmd]).output()
    };
    let out = out.map_err(|e| format!("cannot run install command: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "install command failed ({}): {}",
            out.status,
            err.trim()
        ));
    }
    Ok(())
}

pub(super) fn confirm(prompt: &str) -> bool {
    if !std::io::stdin().is_terminal() {
        return false;
    }
    print!("{prompt} [y/N]: ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

pub(super) fn print_table(detected: &[DetectedHarness]) {
    println!("== Harnesses");
    for d in detected {
        println!(
            "  {:<15} {:<9} {}",
            d.id,
            if d.installed { "installed" } else { "missing" },
            d.binary
                .as_ref()
                .map(|b| b.display().to_string())
                .unwrap_or_else(|| "not found on PATH or extra dirs".to_string())
        );
    }
}

pub fn cmd_harness(argv: &[String], state_dir: &Path) -> i32 {
    let Some(sub) = argv.first().map(String::as_str) else {
        println!("{USAGE}");
        return 0;
    };
    if matches!(sub, "-h" | "--help" | "help") {
        println!("{USAGE}");
        return 0;
    }
    match sub {
        "mcp" => return mcp_clients::cmd_harness_mcp(&argv[1..]),
        "recommend" => return cli_ext::cmd_recommend(argv, state_dir),
        "compare" => return cli_ext::cmd_compare(argv, state_dir),
        "run" => return cli_ext::cmd_run(argv, state_dir),
        "test-drive" => return cli_ext::cmd_test_drive(argv, state_dir),
        "audit" => return cli_ext::cmd_audit(argv, state_dir),
        "skills" => return cli_ext::cmd_skills(argv),
        "intel" => return cli_ext::cmd_intel(argv, state_dir),
        _ => {}
    }
    let entries = match load_harnesses(state_dir) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    match sub {
        "list" => cmd_list(argv, &entries, state_dir),
        "prereqs" => cli_ext::cmd_prereqs(argv, &entries, state_dir),
        "select" => cmd_select(argv, &entries, state_dir),
        "sync-models" => cmd_sync_models(argv, &entries, state_dir),
        "migrate" => cmd_migrate(argv, &entries, state_dir),
        other => {
            eprintln!("locaility harness: unknown command '{other}'\n{USAGE}");
            2
        }
    }
}

fn parse_tier_filter(raw: &str) -> Option<HarnessTier> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "recommended" => Some(HarnessTier::Recommended),
        "verified" => Some(HarnessTier::Verified),
        "community" => Some(HarnessTier::Community),
        "utility" => Some(HarnessTier::Utility),
        _ => None,
    }
}

fn cmd_list(argv: &[String], entries: &[HarnessEntry], state_dir: &Path) -> i32 {
    let mut as_json = false;
    let mut installed_only = false;
    let mut tier_filter: Option<HarnessTier> = None;
    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--json" => as_json = true,
            "--all" => {}
            "--installed" => installed_only = true,
            "--tier" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => match parse_tier_filter(&v) {
                    Some(t) => tier_filter = Some(t),
                    None => {
                        eprintln!("locaility harness list: unknown --tier '{v}'");
                        return 2;
                    }
                },
                Err(e) => {
                    eprintln!("locaility harness list: {e}");
                    return 2;
                }
            },
            other => {
                eprintln!("locaility harness list: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }

    let detected = detect_all(state_dir);
    let filtered: Vec<&HarnessEntry> = entries
        .iter()
        .filter(|e| tier_filter.is_none_or(|t| e.tier == t))
        .filter(|e| {
            !installed_only
                || detected
                    .iter()
                    .any(|d| d.id == e.id && d.installed)
        })
        .collect();

    if as_json {
        let gw_base = wire::gateway_base_url(&load_config_json(state_dir));
        let mut items = Vec::with_capacity(filtered.len());
        for e in filtered {
            let det = detected.iter().find(|d| d.id == e.id);
            items.push(json!({
                "id": e.id,
                "name": e.display_name(),
                "tier": e.tier,
                "protocol": e.protocol,
                "prereqs": e.prereqs,
                "recommended": e.recommended,
                "legacy": e.legacy,
                "footprint": e.footprint,
                "fit": e.fit,
                "config_path": e.config_path,
                "installed": det.is_some_and(|d| d.installed),
                "binary": det.and_then(|d| d.binary.as_ref().map(|b| b.display().to_string())),
                "wired": wire::is_wired(e, &gw_base),
                "install_cmd": e.install_cmd,
                "run_template": e.run_template,
                "read_only_template": e.read_only_template,
                "native_skill_dirs": e.native_skill_dirs,
                "capabilities": e.capabilities,
                "pairing_hints": e.pairing_hints,
                "rubric": e.rubric,
            }));
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&json!(items)).unwrap_or_default()
        );
        return 0;
    }
    let filtered_det: Vec<DetectedHarness> = detected
        .into_iter()
        .filter(|d| filtered.iter().any(|e| e.id == d.id))
        .collect();
    print_table(&filtered_det);
    for e in filtered {
        println!("  {:<15} [{:?}] {}", e.id, e.tier, e.fit);
    }
    0
}

fn save_auto_mode(
    state_dir: &Path,
    selector_id: &str,
    exclude_override: Option<Vec<String>>,
    dry_run: bool,
) -> Result<Value, String> {
    let mut cfg = load_config_json(state_dir);
    let existing = load_harness_config_block(&cfg);
    let exclude = exclude_override.unwrap_or(existing.exclude);
    let mut h_obj = json!({
        "id": selector_id,
        "exclude": exclude,
        "auto_sync_installed": true,
    });
    if !existing.custom.is_empty() {
        h_obj["custom"] = serde_json::to_value(&existing.custom).unwrap_or_else(|_| json!([]));
    }
    if dry_run {
        println!(
            "  would save dynamic harness '{}' to {}",
            selector_id,
            state_dir.join("config.json").display()
        );
        return Ok(cfg);
    }
    let obj = cfg
        .as_object_mut()
        .ok_or_else(|| "config.json is not an object".to_string())?;
    obj.insert("harness".into(), h_obj);
    let _ = crate::setup::mark_status(&mut cfg, "harness", "configured");
    let path = state_dir.join("config.json");
    if path.is_file() {
        let _ = version::backup_config(state_dir);
    }
    kit::atomic_write(
        &path,
        serde_json::to_string_pretty(&cfg)
            .unwrap_or_default()
            .as_bytes(),
        None,
    )?;
    Ok(cfg)
}

fn cmd_select(argv: &[String], entries: &[HarnessEntry], state_dir: &Path) -> i32 {
    let mut target_id: Option<String> = None;
    let mut guided = false;
    let mut install_flag = false;
    let mut install_prereqs_flag = false;
    let mut dry_run = false;
    let mut exclude_override: Option<Vec<String>> = None;
    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--guided" => guided = true,
            "--install" | "--install-harness" => install_flag = true,
            "--install-prereqs" => install_prereqs_flag = true,
            "--dry-run" => dry_run = true,
            "--exclude" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => {
                    exclude_override = Some(
                        v.split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect(),
                    );
                }
                Err(e) => {
                    eprintln!("locaility harness select: {e}");
                    return 2;
                }
            },
            s if s.starts_with('-') => {
                eprintln!("locaility harness select: unknown option {s}");
                return 2;
            }
            s => target_id = Some(s.to_string()),
        }
        i += 1;
    }

    if guided && target_id.is_none() {
        let cfg = load_config_json(state_dir);
        match recommend::run_guided_picker(state_dir, &cfg) {
            Ok(Some(chosen)) => target_id = Some(chosen),
            Ok(None) => return 0,
            Err(e) => {
                eprintln!("locaility: {e}");
                return 2;
            }
        }
    }

    let Some(id) = target_id else {
        eprintln!("usage: locaility harness select <id|auto|--guided> [--install] [--install-prereqs] [--exclude IDS] [--dry-run]");
        return 2;
    };

    if is_valid_auto_selector(&id) {
        let cfg = match save_auto_mode(state_dir, &id, exclude_override, dry_run) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("locaility: {e}");
                return 2;
            }
        };
        match wire::sync_installed_harnesses(state_dir, &cfg, dry_run) {
            Ok(synced) => {
                println!(
                    "harness:   {} (dynamic auto pool across {} wired harness(es))",
                    id,
                    synced.len()
                );
                for r in synced {
                    println!("           synced {:<14} {} ({})", r.id, r.action, r.path.display());
                }
            }
            Err(e) => eprintln!("  WARNING: multi-harness config sync failed: {e}"),
        }
        return 0;
    }

    if let Ok(cat) = load_catalog(state_dir) {
        let mut all_graveyard = cat.graveyard;
        if let Some(hi) = load_verified_harness_intel(state_dir) {
            all_graveyard.extend(hi.graveyard_updates);
        }
        if let Some(g) = find_graveyard_match(&all_graveyard, &id) {
            eprintln!(
                "locaility: '{}' is blocked by the harness graveyard ({}): {}\n  vetted local replacement: {}",
                g.id,
                g.status,
                g.reason,
                g.replacement_id.as_deref().unwrap_or("opencode")
            );
            return 2;
        }
    }

    let entry = match find_entry(entries, &id) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    let detected = detect_all(state_dir);
    let installed = detected.iter().any(|d| d.id == entry.id && d.installed);
    if !installed {
        if let Err(e) = prereqs::ensure_prereqs_cli(
            Some(&entry.id),
            &entry.prereqs,
            install_prereqs_flag,
            dry_run,
        ) {
            eprintln!("locaility: {e}");
            return 2;
        }
        let Some(cmd) = entry.effective_install_cmd() else {
            eprintln!("'{}' is not installed and has no install command", entry.id);
            return 2;
        };
        if !install_flag {
            if std::io::stdin().is_terminal() {
                println!("'{}' is not installed. Install it now?", entry.id);
                println!("  {cmd}");
                if !confirm("install") {
                    println!("skipped; re-run with --install to allow the install command");
                    return 1;
                }
            } else {
                eprintln!(
                    "'{}' is not installed; re-run with --install to allow running its install command",
                    entry.id
                );
                return 2;
            }
        }
        if dry_run {
            println!("  would run install command: {cmd}");
        } else if let Err(e) = run_install_cmd(cmd) {
            eprintln!("locaility: {e}");
            return 2;
        }
    }
    if let Err(e) = save_selection(state_dir, entry, dry_run) {
        eprintln!("locaility: {e}");
        return 2;
    }
    match wire::sync_harness_config(entry, &load_config_json(state_dir), dry_run) {
        Ok(res) => {
            let bak = res
                .backup
                .map(|b| format!("  backup: {}", b.display()))
                .unwrap_or_default();
            println!("harness:   {} {}{}", entry.id, res.action, bak);
            println!("           config: {}", res.path.display());
        }
        Err(e) => eprintln!("  WARNING: harness config sync failed: {e}"),
    }
    if dry_run {
        println!("(dry run: nothing was written)");
    } else {
        println!("tip: locaility harness migrate [--dry-run]");
    }
    0
}

fn cmd_sync_models(argv: &[String], entries: &[HarnessEntry], state_dir: &Path) -> i32 {
    let dry_run = argv.iter().any(|a| a == "--dry-run");
    let sync_all_installed = argv.iter().any(|a| a == "--installed");
    let mut harness_arg: Option<&str> = None;
    let mut i = 1;
    while i < argv.len() {
        if argv[i] == "--harness" {
            i += 1;
            harness_arg = argv.get(i).map(String::as_str);
        }
        i += 1;
    }
    let cfg = load_config_json(state_dir);
    let saved_id = cfg.pointer("/harness/id").and_then(Value::as_str);
    if sync_all_installed
        || (harness_arg.is_none() && saved_id.is_some_and(is_valid_auto_selector))
    {
        match wire::sync_installed_harnesses(state_dir, &cfg, dry_run) {
            Ok(results) => {
                for res in results {
                    let bak = res
                        .backup
                        .map(|b| format!("  backup: {}", b.display()))
                        .unwrap_or_default();
                    println!("harness:   {} {}{}", res.id, res.action, bak);
                    println!("           config: {}", res.path.display());
                }
                return 0;
            }
            Err(e) => {
                eprintln!("locaility: {e}");
                return 2;
            }
        }
    }
    let entry = if let Some(id) = harness_arg {
        match find_entry(entries, id) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("locaility: {e}");
                return 2;
            }
        }
    } else {
        let Some(id) = saved_id else {
            eprintln!("no harness saved; run: locaility harness select <id|auto>");
            return 2;
        };
        match find_entry(entries, id) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("locaility: {e}");
                return 2;
            }
        }
    };
    match wire::sync_harness_config(entry, &cfg, dry_run) {
        Ok(res) => {
            let bak = res
                .backup
                .map(|b| format!("  backup: {}", b.display()))
                .unwrap_or_default();
            println!("harness:   {} {}{}", res.id, res.action, bak);
            println!("           config: {}", res.path.display());
            0
        }
        Err(e) => {
            eprintln!("locaility: {e}");
            2
        }
    }
}
