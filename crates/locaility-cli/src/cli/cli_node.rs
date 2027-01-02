// crates/locaility-cli/src/cli/cli_node.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `locaility node`: four-quadrant worker node lifecycle CLI (non-AI interactive
//! wizard, non-AI flags, AI `--dry-run --json`, and direct delegation to
//! `locaility service --node`). Reusable CRUD/SSH/token helpers remain in
//! `crate::node::cli` (`crud`, `ssh`, `env_file`) so `control` and MCP share
//! the same execution core without pulling CLI prompt helpers into server code.

use std::io::IsTerminal;
use std::path::Path;

use serde_json::Value;

use crate::cli_install::prompt_line;
use crate::cli_kit::take_opt_val;
use crate::node::cli::crud::{
    add_node_exec, edit_node_exec, list_nodes_json, remove_node_exec, rotate_node_token_exec,
    status_nodes_json, update_nodes_exec, NodeAddReq, NodeEditReq,
};
use crate::node::cli::env_file;
use crate::service::DEFAULT_NODE_PORT;

const NODE_USAGE: &str = "usage: locaility node <subcommand> [options]

Subcommands:
  list [--json]                                 list configured remote worker nodes
  status [NAME] [--json]                        probe health and slot status of worker nodes
  add [NAME] [--ssh [USER@]HOST] [--url URL]    provision over SSH or pair an existing worker
      [--ssh-port N] [--prompt-token] [--token-env VAR] [--advertise-host HOST] [--port 18770]
      [--service user|system|none] [--allow-downloads] [--allow-plaintext] [--layout ID]
      [--tags t1,t2] [--weight W] [--priority P] [--from-source] [--dry-run] [--yes] [--json]
  edit <NAME> [--url URL] [--ssh [USER@]HOST] [--enable|--disable] [--tags t1,t2]
      [--weight W] [--priority P] [--allow-plaintext true|false] [--dry-run] [--json]
  remove <NAME> [--purge-remote] [--dry-run] [--yes] [--json]
  rotate-token <NAME> [--dry-run] [--json]      zero-downtime 3-step token rotation over SSH
  update [NAME|--all] [--from-source] [--dry-run] [--json]
  join [--coordinator <ID|URL|auto>] [...]      submit LAN SAS join request to a coordinator
  pending [--json]                              list pending worker join requests
  approve <ID|NAME> [--code DDD-DDD] [--as N]   verify SAS/fingerprint and approve worker
  reject <ID|NAME> [--reason TEXT] [--json]     reject a pending worker join request
  revoke <NAME|ID> [--in-flight cancel|drain]   revoke a paired worker and record a tombstone
  leave [--yes] [--json]                        drop local paired worker credentials
  service <install|remove|restart|status> [...] manage the local locaility-node service";

fn print_out(val: &Value, as_json: bool, summary: impl FnOnce(&Value)) {
    if as_json || val.get("dry_run").and_then(Value::as_bool) == Some(true) {
        println!(
            "{}",
            serde_json::to_string_pretty(val).unwrap_or_else(|_| "{}".to_string())
        );
    } else {
        summary(val);
    }
}

pub fn cmd_node(argv: &[String], state_dir: &Path) -> i32 {
    let Some(sub) = argv.first().map(String::as_str) else {
        println!("{NODE_USAGE}");
        return 0;
    };
    match sub {
        "-h" | "--help" | "help" => {
            println!("{NODE_USAGE}");
            0
        }
        "list" => cmd_list(&argv[1..], state_dir),
        "status" => cmd_status(&argv[1..], state_dir),
        "add" | "install-remote" => cmd_add(&argv[1..], state_dir),
        "edit" => cmd_edit(&argv[1..], state_dir),
        "remove" | "rm" => cmd_remove(&argv[1..], state_dir),
        "rotate-token" => cmd_rotate(&argv[1..], state_dir),
        "update" => cmd_update(&argv[1..], state_dir),
        "join" => crate::cli_node_pairing::cmd_join(&argv[1..], state_dir),
        "pending" => crate::cli_node_pairing::cmd_pending(&argv[1..], state_dir),
        "approve" => crate::cli_node_pairing::cmd_approve(&argv[1..], state_dir),
        "reject" => crate::cli_node_pairing::cmd_reject(&argv[1..], state_dir),
        "revoke" => crate::cli_node_pairing::cmd_revoke(&argv[1..], state_dir),
        "leave" => crate::cli_node_pairing::cmd_leave(&argv[1..], state_dir),
        "service" => cmd_node_service(&argv[1..], state_dir),
        other => {
            eprintln!("locaility node: unknown subcommand '{other}'\n{NODE_USAGE}");
            2
        }
    }
}

fn cmd_list(argv: &[String], state_dir: &Path) -> i32 {
    let as_json = argv.iter().any(|a| a == "--json");
    let out = list_nodes_json(state_dir);
    print_out(&out, as_json, |v| {
        let arr = v
            .get("nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if arr.is_empty() {
            println!("no remote worker nodes configured");
            return;
        }
        for n in arr {
            let name = n.get("name").and_then(Value::as_str).unwrap_or("");
            let url = n.get("url").and_then(Value::as_str).unwrap_or("");
            let enabled = n.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            let slots = n
                .get("slots")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            let tok = if n
                .get("token_present")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                "token=ok"
            } else {
                "token=missing"
            };
            println!(
                "{:<16} {:<8} {:<28} slots={} {}",
                name,
                if enabled { "enabled" } else { "disabled" },
                url,
                slots,
                tok
            );
        }
    });
    0
}

fn cmd_status(argv: &[String], state_dir: &Path) -> i32 {
    let as_json = argv.iter().any(|a| a == "--json");
    let name = argv
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str);
    match status_nodes_json(state_dir, name) {
        Ok(out) => {
            print_out(&out, as_json, |v| {
                for n in v
                    .get("nodes")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                {
                    let nm = n.get("name").and_then(Value::as_str).unwrap_or("");
                    let reach = n.get("reachable").and_then(Value::as_bool).unwrap_or(false);
                    let ver = n
                        .pointer("/health/version")
                        .and_then(Value::as_str)
                        .unwrap_or("-");
                    let busy = n
                        .pointer("/health/busy_slots")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    println!(
                        "{:<16} {:<11} version={:<10} busy_slots={}",
                        nm,
                        if reach { "reachable" } else { "unreachable" },
                        ver,
                        busy
                    );
                }
            });
            0
        }
        Err(e) => {
            eprintln!("locaility node status: {e}");
            1
        }
    }
}

fn parse_tags(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn cmd_add(argv: &[String], state_dir: &Path) -> i32 {
    let mut name: Option<String> = None;
    let mut ssh_target: Option<String> = None;
    let mut ssh_port: Option<u16> = None;
    let mut url: Option<String> = None;
    let mut prompt_token = false;
    let mut token_env: Option<String> = None;
    let mut advertise_host: Option<String> = None;
    let mut port = DEFAULT_NODE_PORT;
    let mut service_scope = "user".to_string();
    let mut scope_explicit = false;
    let mut allow_downloads = false;
    let mut allow_plaintext: Option<bool> = None;
    let mut layout: Option<String> = None;
    let mut tags = Vec::new();
    let mut weight: Option<f64> = None;
    let mut priority: Option<i32> = None;
    let mut from_source = false;
    let mut dry_run = false;
    let mut yes = false;
    let mut as_json = false;

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        let res: Result<(), String> = (|| {
            match k {
                "--ssh" => ssh_target = Some(take_opt_val(argv, &mut i, inline, k)?),
                "--ssh-port" => {
                    ssh_port = Some(
                        take_opt_val(argv, &mut i, inline, k)?
                            .parse()
                            .map_err(|_| "--ssh-port must be a valid port".to_string())?,
                    );
                }
                "--url" => url = Some(take_opt_val(argv, &mut i, inline, k)?),
                "--prompt-token" => prompt_token = true,
                "--token-env" => token_env = Some(take_opt_val(argv, &mut i, inline, k)?),
                "--advertise-host" => advertise_host = Some(take_opt_val(argv, &mut i, inline, k)?),
                "--port" => {
                    port = take_opt_val(argv, &mut i, inline, k)?
                        .parse()
                        .map_err(|_| "--port must be a valid port".to_string())?;
                }
                "--service" => {
                    let s = take_opt_val(argv, &mut i, inline, k)?.to_ascii_lowercase();
                    if !matches!(s.as_str(), "user" | "system" | "none") {
                        return Err("--service must be user, system, or none".to_string());
                    }
                    service_scope = s;
                    scope_explicit = true;
                }
                "--allow-downloads" => allow_downloads = true,
                "--allow-plaintext" => {
                    allow_plaintext = Some(match inline {
                        Some(v) => !matches!(v, "false" | "0" | "no"),
                        None => true,
                    });
                }
                "--layout" => layout = Some(take_opt_val(argv, &mut i, inline, k)?),
                "--tags" => tags = parse_tags(&take_opt_val(argv, &mut i, inline, k)?),
                "--weight" => {
                    weight = Some(
                        take_opt_val(argv, &mut i, inline, k)?
                            .parse()
                            .map_err(|_| "--weight must be a number".to_string())?,
                    );
                }
                "--priority" => {
                    priority = Some(
                        take_opt_val(argv, &mut i, inline, k)?
                            .parse()
                            .map_err(|_| "--priority must be an integer".to_string())?,
                    );
                }
                "--from-source" => from_source = true,
                "--dry-run" => dry_run = true,
                "--yes" | "-y" => yes = true,
                "--json" => as_json = true,
                other if !other.starts_with('-') && name.is_none() => {
                    name = Some(other.to_string());
                }
                other => return Err(format!("unknown option '{other}'")),
            }
            Ok(())
        })();
        if let Err(e) = res {
            eprintln!("locaility node add: {e}");
            return 2;
        }
        i += 1;
    }

    let interactive = std::io::stdin().is_terminal() && !yes && !as_json && !dry_run;
    if interactive && name.is_none() {
        let ans = prompt_line("Worker node name", "worker-1");
        if !ans.trim().is_empty() {
            name = Some(ans.trim().to_string());
        }
    }
    if interactive && ssh_target.is_none() && url.is_none() {
        let ans = prompt_line("SSH target (user@host) or existing http(s):// URL", "");
        let trimmed = ans.trim();
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            url = Some(trimmed.to_string());
            if !prompt_token {
                let pt = prompt_line("Enter existing worker bearer token now? (y/N)", "y");
                prompt_token = matches!(pt.trim().to_ascii_lowercase().as_str(), "y" | "yes" | "");
            }
        } else if !trimmed.is_empty() {
            ssh_target = Some(trimmed.to_string());
        }
    }
    if interactive && ssh_target.is_some() && !scope_explicit {
        let ans = prompt_line("Remote service scope (user/system/none)", "user");
        let lower = ans.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "user" | "system" | "none") {
            service_scope = lower;
        }
    }

    let Some(name) = name else {
        eprintln!("locaility node add: node NAME is required");
        return 2;
    };
    let token = if prompt_token && !dry_run {
        match env_file::read_token_from_tty_or_stdin() {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!("locaility node add: {e}");
                return 1;
            }
        }
    } else {
        None
    };

    let req = NodeAddReq {
        name,
        ssh_target,
        ssh_port,
        url,
        token,
        token_env,
        advertise_host,
        port,
        service_scope,
        allow_downloads,
        allow_plaintext,
        layout,
        tags,
        weight,
        priority,
        from_source,
        batch_mode: as_json || yes || !std::io::stdin().is_terminal(),
        dry_run,
    };
    match add_node_exec(state_dir, &req) {
        Ok(out) => {
            print_out(&out, as_json, |v| {
                println!(
                    "added node '{}' ({}, token_env={})",
                    v["node"].as_str().unwrap_or(""),
                    v["url"].as_str().unwrap_or(""),
                    v["token_env"].as_str().unwrap_or("")
                );
            });
            0
        }
        Err(e) => {
            eprintln!("locaility node add: {e}");
            1
        }
    }
}

fn cmd_edit(argv: &[String], state_dir: &Path) -> i32 {
    let mut name: Option<String> = None;
    let mut url: Option<String> = None;
    let mut ssh_target: Option<String> = None;
    let mut enabled: Option<bool> = None;
    let mut tags: Option<Vec<String>> = None;
    let mut weight: Option<f64> = None;
    let mut priority: Option<i32> = None;
    let mut allow_plaintext: Option<bool> = None;
    let mut dry_run = false;
    let mut as_json = false;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        let res: Result<(), String> = (|| {
            match k {
                "--url" => url = Some(take_opt_val(argv, &mut i, inline, k)?),
                "--ssh" => ssh_target = Some(take_opt_val(argv, &mut i, inline, k)?),
                "--enable" => enabled = Some(true),
                "--disable" => enabled = Some(false),
                "--tags" => tags = Some(parse_tags(&take_opt_val(argv, &mut i, inline, k)?)),
                "--weight" => {
                    weight = Some(
                        take_opt_val(argv, &mut i, inline, k)?
                            .parse()
                            .map_err(|_| "bad --weight".to_string())?,
                    );
                }
                "--priority" => {
                    priority = Some(
                        take_opt_val(argv, &mut i, inline, k)?
                            .parse()
                            .map_err(|_| "bad --priority".to_string())?,
                    );
                }
                "--allow-plaintext" => {
                    let v = take_opt_val(argv, &mut i, inline, k)?;
                    allow_plaintext = Some(!matches!(v.as_str(), "false" | "0" | "no"));
                }
                "--dry-run" => dry_run = true,
                "--json" => as_json = true,
                other if !other.starts_with('-') && name.is_none() => {
                    name = Some(other.to_string())
                }
                other => return Err(format!("unknown option '{other}'")),
            }
            Ok(())
        })();
        if let Err(e) = res {
            eprintln!("locaility node edit: {e}");
            return 2;
        }
        i += 1;
    }
    let Some(name) = name else {
        eprintln!("locaility node edit: node NAME is required");
        return 2;
    };
    let req = NodeEditReq {
        name,
        url,
        enabled,
        tags,
        weight,
        priority,
        allow_plaintext,
        ssh_target,
        dry_run,
    };
    match edit_node_exec(state_dir, &req) {
        Ok(out) => {
            print_out(&out, as_json, |v| {
                println!("updated node '{}'", v["node"].as_str().unwrap_or(""));
            });
            0
        }
        Err(e) => {
            eprintln!("locaility node edit: {e}");
            1
        }
    }
}

fn cmd_remove(argv: &[String], state_dir: &Path) -> i32 {
    let as_json = argv.iter().any(|a| a == "--json");
    let dry_run = argv.iter().any(|a| a == "--dry-run");
    let purge = argv.iter().any(|a| a == "--purge-remote");
    let yes = argv.iter().any(|a| a == "--yes" || a == "-y");
    let Some(name) = argv.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("locaility node remove: node NAME is required");
        return 2;
    };
    if !yes && !dry_run && !as_json && std::io::stdin().is_terminal() {
        let ans = prompt_line(&format!("Remove node '{name}'? (y/N)"), "n");
        if !matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("aborted");
            return 0;
        }
    }
    let batch = as_json || yes || !std::io::stdin().is_terminal();
    match remove_node_exec(state_dir, name, purge, batch, dry_run) {
        Ok(out) => {
            print_out(&out, as_json, |v| {
                println!("removed node '{}'", v["node"].as_str().unwrap_or(""));
            });
            0
        }
        Err(e) => {
            eprintln!("locaility node remove: {e}");
            1
        }
    }
}

fn cmd_rotate(argv: &[String], state_dir: &Path) -> i32 {
    let as_json = argv.iter().any(|a| a == "--json");
    let dry_run = argv.iter().any(|a| a == "--dry-run");
    let Some(name) = argv.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("locaility node rotate-token: node NAME is required");
        return 2;
    };
    let batch = as_json || !std::io::stdin().is_terminal();
    match rotate_node_token_exec(state_dir, name, batch, dry_run) {
        Ok(out) => {
            print_out(&out, as_json, |v| {
                println!("rotated token for '{}'", v["node"].as_str().unwrap_or(""));
            });
            0
        }
        Err(e) => {
            eprintln!("locaility node rotate-token: {e}");
            1
        }
    }
}

fn cmd_update(argv: &[String], state_dir: &Path) -> i32 {
    let as_json = argv.iter().any(|a| a == "--json");
    let dry_run = argv.iter().any(|a| a == "--dry-run");
    let from_source = argv.iter().any(|a| a == "--from-source");
    let all = argv.iter().any(|a| a == "--all");
    let target = argv
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str);
    if !all && target.is_none() {
        eprintln!("locaility node update: specify a node NAME or --all");
        return 2;
    }
    let batch = as_json || !std::io::stdin().is_terminal();
    match update_nodes_exec(
        state_dir,
        if all { None } else { target },
        from_source,
        batch,
        dry_run,
    ) {
        Ok(out) => {
            print_out(&out, as_json, |v| {
                for r in v
                    .get("results")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                {
                    println!(
                        "{}: {}",
                        r["node"].as_str().unwrap_or(""),
                        r["status"].as_str().unwrap_or("")
                    );
                }
            });
            0
        }
        Err(e) => {
            eprintln!("locaility node update: {e}");
            1
        }
    }
}

fn cmd_node_service(argv: &[String], state_dir: &Path) -> i32 {
    let mut forwarded = Vec::with_capacity(argv.len() + 1);
    if let Some(first) = argv.first() {
        forwarded.push(first.clone());
        forwarded.push("--node".to_string());
        forwarded.extend_from_slice(&argv[1..]);
    } else {
        forwarded.push("status".to_string());
        forwarded.push("--node".to_string());
    }
    crate::service::cmd_service(&forwarded, state_dir)
}
