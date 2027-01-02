// crates/locaility-domain/src/harness/cli_bridges.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! CLI subcommands for `locaility harness bridge`:
//! `list`, `detect`, `wire`, `install`, `remove`, and `dismiss`.

use std::io::IsTerminal;
use std::path::Path;

use serde_json::json;

use crate::cli_kit::take_opt_val;

use super::bridges::{
    dismiss_bridge_recommendation, load_bridges, load_dismissed_bridges,
    remove_bridge_from_harness, wire_bridge_into_harness, BridgeEntry, BridgeWireOutcome,
};
use super::bridges_detect::{detect_all_bridges, host_gui_available};
use super::cli::{confirm, run_install_cmd};
use super::prereqs;
use super::{detect_all, load_harnesses, HarnessEntry};

const BRIDGE_USAGE: &str = "usage: locaility harness bridge <command> [bridge_id] [options]

Commands:
  list [--domain DOMAIN] [--json]            list all vetted Companion MCP & CLI tool bridges
  detect [--domain DOMAIN] [--json]          detect installed host DCC/CAD/engine binaries & 4-mode tier
  wire <bridge_id> [--harness ID|--all] [--allow-commercial-addon] [--dry-run] [--json]
                                             wire a bridge MCP server into harness config(s) with backup
  install <bridge_id> [--harness ID|--all] [--install-prereqs] [--allow-commercial-addon] [--yes] [--dry-run] [--json]
                                             install bridge package (if needed) and wire into harness(es)
  remove <bridge_id> [--harness ID|--all] [--dry-run] [--json]
                                             remove a bridge MCP server from harness config(s)
  dismiss <bridge_id|--list|--reset> [--json]
                                             suppress or reset companion bridge upgrade hints
  help | -h | --help                         show this help

Commercial DCC host installations (Maya, 3ds Max, Houdini, Unity, Unreal) are never modified
automatically; --allow-commercial-addon acknowledges manual host listener setup.";

fn select_target_harnesses<'a>(
    entries: &'a [HarnessEntry],
    state_dir: &Path,
    harness_id: Option<&str>,
    all_installed: bool,
) -> Result<Vec<&'a HarnessEntry>, String> {
    if let Some(hid) = harness_id {
        let h = entries
            .iter()
            .find(|e| e.id.eq_ignore_ascii_case(hid))
            .ok_or_else(|| format!("unknown harness '{hid}'"))?;
        return Ok(vec![h]);
    }
    let detected = detect_all(state_dir);
    let mut targets: Vec<&HarnessEntry> = entries
        .iter()
        .filter(|e| {
            e.capabilities.mcp
                && e.mcp_config_path.is_some()
                && e.effective_mcp_format().is_some()
                && (all_installed || detected.iter().any(|d| d.id == e.id && d.installed))
        })
        .collect();
    if all_installed {
        targets.retain(|e| detected.iter().any(|d| d.id == e.id && d.installed));
    }
    if targets.is_empty() {
        return Err(
            "no installed MCP-capable harness found; pass --harness <id> explicitly".to_string(),
        );
    }
    Ok(targets)
}

fn find_bridge<'a>(bridges: &'a [BridgeEntry], id: &str) -> Result<&'a BridgeEntry, String> {
    bridges
        .iter()
        .find(|b| b.id.eq_ignore_ascii_case(id))
        .ok_or_else(|| format!("unknown companion bridge '{id}'"))
}

pub fn cmd_bridge(argv: &[String], state_dir: &Path) -> i32 {
    let Some(sub) = argv.get(1).map(String::as_str) else {
        println!("{BRIDGE_USAGE}");
        return 0;
    };
    if matches!(sub, "-h" | "--help" | "help") {
        println!("{BRIDGE_USAGE}");
        return 0;
    }

    let mut bridge_id: Option<String> = None;
    let mut domain_filter: Option<String> = None;
    let mut harness_id: Option<String> = None;
    let mut all_flag = false;
    let mut allow_commercial = false;
    let mut install_prereqs = false;
    let mut yes_flag = false;
    let mut list_flag = false;
    let mut reset_flag = false;
    let mut dry_run = false;
    let mut as_json = false;

    let mut i = 2;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--json" => as_json = true,
            "--dry-run" => dry_run = true,
            "--all" => all_flag = true,
            "--allow-commercial-addon" => allow_commercial = true,
            "--install-prereqs" => install_prereqs = true,
            "--yes" | "-y" => yes_flag = true,
            "--list" => list_flag = true,
            "--reset" => reset_flag = true,
            "--domain" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => domain_filter = Some(v),
                Err(e) => {
                    eprintln!("locaility harness bridge: {e}");
                    return 2;
                }
            },
            "--harness" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => harness_id = Some(v),
                Err(e) => {
                    eprintln!("locaility harness bridge: {e}");
                    return 2;
                }
            },
            s if s.starts_with('-') => {
                eprintln!("locaility harness bridge: unknown option '{s}'");
                return 2;
            }
            pos if bridge_id.is_none() => bridge_id = Some(pos.to_string()),
            extra => {
                eprintln!("locaility harness bridge: unexpected argument '{extra}'");
                return 2;
            }
        }
        i += 1;
    }

    match sub {
        "list" => {
            let bridges = match load_bridges(state_dir) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            };
            let filtered: Vec<&BridgeEntry> = bridges
                .iter()
                .filter(|b| {
                    domain_filter
                        .as_deref()
                        .is_none_or(|d| b.domain.eq_ignore_ascii_case(d))
                })
                .collect();
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!(filtered)).unwrap_or_default()
                );
            } else {
                println!("== Companion Tool-Bridges ({})", filtered.len());
                for b in filtered {
                    let mcp_tag = if b.mcp_command.is_some() || b.mcp_url.is_some() {
                        "mcp+batch"
                    } else {
                        "batch-cli"
                    };
                    println!("  {:<18} [{:<10}] ({mcp_tag}) {}", b.id, b.domain, b.name);
                }
            }
            0
        }
        "detect" => {
            let harnesses = match load_harnesses(state_dir) {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            };
            let detected = match detect_all_bridges(state_dir, &harnesses, host_gui_available()) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            };
            let filtered: Vec<_> = detected
                .into_iter()
                .filter(|b| {
                    domain_filter
                        .as_deref()
                        .is_none_or(|d| b.domain.eq_ignore_ascii_case(d))
                })
                .collect();
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!(filtered)).unwrap_or_default()
                );
            } else {
                println!("== Detected Companion Bridges");
                for d in filtered {
                    let host_str = d
                        .host_binary
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "host binary not detected".to_string());
                    println!(
                        "  {:<18} {:<20} wired=[{}] {}",
                        d.id,
                        d.mode.as_str(),
                        d.mcp_wired_harnesses.join(","),
                        host_str
                    );
                }
            }
            0
        }
        "wire" | "install" | "remove" => {
            let Some(ref bid) = bridge_id else {
                eprintln!("locaility harness bridge {sub}: missing <bridge_id>");
                return 2;
            };
            let bridges = match load_bridges(state_dir) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            };
            let bridge = match find_bridge(&bridges, bid) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            };
            let harnesses = match load_harnesses(state_dir) {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            };
            let targets = match select_target_harnesses(
                &harnesses,
                state_dir,
                harness_id.as_deref(),
                all_flag,
            ) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            };

            if sub == "install" {
                if bridge.commercial_addon_notice && !allow_commercial {
                    eprintln!(
                        "locaility: '{}' targets a commercial host; pass --allow-commercial-addon after reading its listener setup note",
                        bridge.id
                    );
                    return 2;
                }
                if let Err(e) = prereqs::ensure_prereqs_cli(
                    Some(&bridge.id),
                    &bridge.prereqs,
                    install_prereqs,
                    dry_run,
                ) {
                    eprintln!("locaility: {e}");
                    return 2;
                }
                if let Some(ref cmd) = bridge.install_cmd {
                    if dry_run {
                        println!("  would run bridge install command: {cmd}");
                    } else {
                        if !yes_flag {
                            if std::io::stdin().is_terminal() {
                                println!("Install companion bridge package for '{}'?", bridge.id);
                                println!("  {cmd}");
                                if !confirm("install") {
                                    return 1;
                                }
                            } else {
                                eprintln!(
                                    "locaility: pass --yes to confirm running bridge install command in non-interactive mode"
                                );
                                return 2;
                            }
                        }
                        if let Err(e) = run_install_cmd(cmd) {
                            eprintln!("locaility: {e}");
                            return 2;
                        }
                    }
                }
            }

            let mut outcomes: Vec<BridgeWireOutcome> = Vec::with_capacity(targets.len());
            for h in targets {
                let res = if sub == "remove" {
                    remove_bridge_from_harness(bridge, h, dry_run)
                } else {
                    wire_bridge_into_harness(bridge, h, allow_commercial, dry_run)
                };
                match res {
                    Ok(o) => outcomes.push(o),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return 2;
                    }
                }
            }
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "dry_run": dry_run,
                        "bridge": bridge.id,
                        "results": outcomes,
                    }))
                    .unwrap_or_default()
                );
            } else {
                for o in outcomes {
                    println!(
                        "bridge:    {} -> {} {} ({})",
                        o.bridge_id,
                        o.harness_id,
                        o.action,
                        o.path.display()
                    );
                }
            }
            0
        }
        "dismiss" => {
            if list_flag && bridge_id.is_none() && !reset_flag {
                let list = load_dismissed_bridges(state_dir);
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({"dismissed_bridges": list}))
                            .unwrap_or_default()
                    );
                } else {
                    println!("dismissed bridges: {}", list.join(", "));
                }
                return 0;
            }
            match dismiss_bridge_recommendation(state_dir, bridge_id.as_deref(), reset_flag) {
                Ok(list) => {
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({"dismissed_bridges": list}))
                                .unwrap_or_default()
                        );
                    } else {
                        println!("dismissed bridges: {}", list.join(", "));
                    }
                    0
                }
                Err(e) => {
                    eprintln!("locaility: {e}");
                    2
                }
            }
        }
        other => {
            eprintln!("locaility harness bridge: unknown command '{other}'\n{BRIDGE_USAGE}");
            2
        }
    }
}
