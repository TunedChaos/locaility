// gateway/src/harness/cli.rs
//! CLI subcommands for `locaility harness` (list, select, sync-models) plus the
//! shared prompt, table and install-command helpers used by the installer step.

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

use crate::cli_kit::load_config_json;

use super::mcp_clients;
use super::wire;
use super::{
    cmd_migrate, detect_all, find_entry, load_harnesses, save_selection, DetectedHarness,
    HarnessEntry,
};

const USAGE: &str = "usage: locaility harness <command> [options]

Commands:
  list [--json]                              show the harness catalog and detection
  select <id> [--install] [--dry-run]        save a harness and wire it to the gateway
  sync-models [--harness ID] [--dry-run]     refresh the model list in the harness config
  mcp <check|install|remove> [options]       wire/verify locaility MCP visibility across clients
  migrate [--to ID] [--from PLATFORM] [--only CAT] [--copy-skills]
          [--dry-run] [--yes] [--json]       migrate rules/skills/MCP/agents into a harness
  help | -h | --help                        show this help

select never downloads anything by itself: pass --install to allow running the
harness install command, or answer the prompt when a terminal is attached.";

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
            "  {:<9} {:<8} {}",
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
    if sub == "mcp" {
        return mcp_clients::cmd_harness_mcp(&argv[1..]);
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
        "select" => cmd_select(argv, &entries, state_dir),
        "sync-models" => cmd_sync_models(argv, &entries, state_dir),
        "migrate" => cmd_migrate(argv, &entries, state_dir),
        other => {
            eprintln!("locaility harness: unknown command '{other}'\n{USAGE}");
            2
        }
    }
}

fn cmd_list(argv: &[String], entries: &[HarnessEntry], state_dir: &Path) -> i32 {
    let as_json = argv.iter().any(|a| a == "--json");
    let detected = detect_all(state_dir);
    if as_json {
        let gw_base = wire::gateway_base_url(&load_config_json(state_dir));
        let mut items = Vec::new();
        for e in entries {
            let det = detected.iter().find(|d| d.id == e.id);
            items.push(json!({
                "id": e.id,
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
            }));
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&json!(items)).unwrap_or_default()
        );
        return 0;
    }
    print_table(&detected);
    for e in entries {
        println!("  {:<9} {}", e.id, e.fit);
    }
    0
}

fn cmd_select(argv: &[String], entries: &[HarnessEntry], state_dir: &Path) -> i32 {
    let Some(id) = argv.iter().skip(1).find(|a| !a.starts_with('-')) else {
        eprintln!("usage: locaility harness select <id> [--install] [--dry-run]");
        return 2;
    };
    let install_flag = argv.iter().any(|a| a == "--install");
    let dry_run = argv.iter().any(|a| a == "--dry-run");
    let entry = match find_entry(entries, id) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    let detected = detect_all(state_dir);
    let installed = detected.iter().any(|d| d.id == entry.id && d.installed);
    if !installed {
        if !install_flag {
            if std::io::stdin().is_terminal() {
                let Some(cmd) = entry.install_cmd.as_deref() else {
                    eprintln!("'{}' is not installed and has no install command", entry.id);
                    return 2;
                };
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
        let Some(cmd) = entry.install_cmd.as_deref() else {
            eprintln!("'{}' is not installed and has no install command", entry.id);
            return 2;
        };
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
    let entry = if let Some(id) = harness_arg {
        match find_entry(entries, id) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("locaility: {e}");
                return 2;
            }
        }
    } else {
        let Some(id) = cfg.pointer("/harness/id").and_then(Value::as_str) else {
            eprintln!("no harness saved; run: locaility harness select <id>");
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
