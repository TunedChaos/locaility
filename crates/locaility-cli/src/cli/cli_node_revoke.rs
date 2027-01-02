// crates/locaility-cli/src/cli/cli_node_revoke.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M4 CLI subcommands under `locaility node`:
//! `revoke <name|id> [--in-flight cancel|drain] [--reason <text>] [--yes] [--json]`
//! and worker-side `leave [--yes] [--json]`.

use std::io::IsTerminal;
use std::path::Path;

use serde_json::{json, Value};

use super::join::load_local_cfg_or_default;
use crate::cli_install::prompt_line;
use crate::cli_kit::take_opt_val;
use crate::cli_use::{admin_headers, gateway_is_up, gateway_url};
use crate::http_client;
use crate::lan::pairing::revocation::{
    revoke_paired_worker_in_store, worker_leave_local, InFlightRevokePolicy,
};

pub fn cmd_revoke(argv: &[String], state_dir: &Path) -> i32 {
    let mut target: Option<String> = None;
    let mut in_flight_raw: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut yes = false;
    let mut as_json = false;

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        let res: Result<(), String> = (|| {
            match k {
                "--in-flight" => in_flight_raw = Some(take_opt_val(argv, &mut i, inline, k)?),
                "--reason" => reason = Some(take_opt_val(argv, &mut i, inline, k)?),
                "--yes" | "-y" => yes = true,
                "--json" => as_json = true,
                "-h" | "--help" => {
                    println!(
                        "usage: locaility node revoke <name|id|fingerprint> [--in-flight <cancel|drain>] [--reason <text>] [--yes] [--json]"
                    );
                    return Err(String::new());
                }
                pos if !pos.starts_with('-') && target.is_none() => {
                    target = Some(pos.to_string());
                }
                other => return Err(format!("unknown argument '{other}'")),
            }
            Ok(())
        })();
        match res {
            Ok(()) => {}
            Err(msg) if msg.is_empty() => return 0,
            Err(msg) => {
                eprintln!("locaility node revoke: {msg}");
                return 2;
            }
        }
        i += 1;
    }

    let Some(target) = target else {
        eprintln!("locaility node revoke: worker name, worker_id, or fingerprint is required");
        return 2;
    };
    let policy = match InFlightRevokePolicy::parse(in_flight_raw.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("locaility node revoke: {e}");
            return 2;
        }
    };

    if !yes && !as_json && std::io::stdin().is_terminal() {
        let ans = prompt_line(
            &format!(
                "Revoke paired worker '{target}' (in-flight: {})? (y/N)",
                policy.as_str()
            ),
            "n",
        );
        if !matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("aborted");
            return 0;
        }
    }

    let cfg = load_local_cfg_or_default(state_dir);
    let gw = gateway_url(&cfg);
    let hdrs = admin_headers(&cfg);
    if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        if rt.block_on(gateway_is_up(&cfg)) {
            let body = json!({
                "in_flight": policy.as_str(),
                "reason": reason,
            });
            let url = format!(
                "{gw}/admin/nodes/pairing/{}/revoke",
                http_client::url_encode_component(&target)
            );
            match rt.block_on(http_client::post_json(&url, &hdrs, &body, 10.0)) {
                Ok((200, resp)) => {
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&resp).unwrap_or_default()
                        );
                    } else {
                        let cancelled = resp
                            .pointer("/node/cancelled_requests")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        println!(
                            "revoked paired worker (in_flight={}, cancelled_requests={cancelled})",
                            policy.as_str()
                        );
                    }
                    return 0;
                }
                Ok((_, resp)) => {
                    let msg = resp
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .unwrap_or("revocation failed");
                    eprintln!("locaility node revoke: {msg}");
                    return 1;
                }
                Err(_) => {}
            }
        }
    }

    match revoke_paired_worker_in_store(state_dir, &target, "cli_admin", reason.as_deref()) {
        Ok((_tombstone, approved)) => {
            let out = json!({
                "revoked": true,
                "node": {
                    "name": approved.name,
                    "worker_id": approved.worker_id,
                    "fingerprint": approved.fingerprint,
                    "in_flight_policy": policy.as_str(),
                    "cancelled_requests": 0,
                    "notified_worker": false,
                }
            });
            if as_json {
                println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
            } else {
                println!(
                    "revoked paired worker (in_flight={}, offline store updated)",
                    policy.as_str()
                );
            }
            0
        }
        Err(e) => {
            eprintln!("locaility node revoke: {e}");
            1
        }
    }
}

pub fn cmd_leave(argv: &[String], state_dir: &Path) -> i32 {
    let mut yes = false;
    let mut as_json = false;
    for arg in argv {
        match arg.as_str() {
            "--yes" | "-y" => yes = true,
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("usage: locaility node leave [--yes] [--json]");
                return 0;
            }
            other => {
                eprintln!("locaility node leave: unknown argument '{other}'");
                return 2;
            }
        }
    }

    if !yes && !as_json && std::io::stdin().is_terminal() {
        let ans = prompt_line("Drop local paired worker credentials? (y/N)", "n");
        if !matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("aborted");
            return 0;
        }
    }

    match worker_leave_local(state_dir) {
        Ok(dropped) => {
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "left": true,
                        "credentials_dropped": dropped,
                    }))
                    .unwrap_or_default()
                );
            } else if dropped {
                println!("dropped local worker pairing credentials");
            } else {
                println!("no local worker pairing credentials present");
            }
            0
        }
        Err(e) => {
            eprintln!("locaility node leave: {e}");
            1
        }
    }
}
