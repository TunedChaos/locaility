// crates/locaility-cli/src/cli/cli_node_pairing.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M3 coordinator-side admin CLI subcommands under `locaility node`:
//! `pending`, `approve`, and `reject` (plus re-export of worker-side `join`).

#[path = "cli_node_join.rs"]
mod join;
pub use join::cmd_join;

#[path = "cli_node_revoke.rs"]
mod revoke;
pub use revoke::{cmd_leave, cmd_revoke};

use std::collections::BTreeSet;
use std::io::IsTerminal;
use std::path::Path;

use serde_json::{json, Value};

use crate::cli_install::prompt_line;
use crate::cli_kit::{load_config_json, take_opt_val};
use crate::cli_use::{admin_headers, gateway_is_up, gateway_url};
use crate::config::Config;
use crate::http_client;
use crate::lan::identity::{IdentityRole, NodeIdentity};
use crate::lan::pairing::store::{
    approve_pending_in_store, list_active_pending, reject_pending_in_store,
};
use crate::node_transport::now_unix_s;

use join::load_local_cfg_or_default;

fn now_u64() -> u64 {
    u64::try_from(now_unix_s().max(0)).unwrap_or(0)
}

pub fn cmd_pending(argv: &[String], state_dir: &Path) -> i32 {
    let as_json = argv.iter().any(|a| a == "--json");
    let cfg = load_local_cfg_or_default(state_dir);
    let gw = gateway_url(&cfg);
    let hdrs = admin_headers(&cfg);
    let payload = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()
        .and_then(|rt| {
            rt.block_on(async {
                if !gateway_is_up(&cfg).await {
                    return None;
                }
                http_client::get_json(&format!("{gw}/admin/nodes/pairing"), &hdrs, 5.0)
                    .await
                    .ok()
                    .filter(|(code, _)| *code == 200)
                    .map(|(_, body)| body)
            })
        })
        .unwrap_or_else(|| {
            let now_s = now_u64();
            let rows: Vec<Value> = list_active_pending(state_dir, now_s)
                .into_iter()
                .map(|r| r.to_public_admin_json(now_s))
                .collect();
            json!({ "pending": rows })
        });

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string())
        );
        return 0;
    }

    let rows = payload
        .get("pending")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if rows.is_empty() {
        println!("no pending worker join requests");
        return 0;
    }
    for r in rows {
        let req_id = r.get("request_id").and_then(Value::as_str).unwrap_or("");
        let name = r.get("proposed_name").and_then(Value::as_str).unwrap_or("");
        let url = r.get("worker_url").and_then(Value::as_str).unwrap_or("");
        let exp = r.get("expires_in_s").and_then(Value::as_u64).unwrap_or(0);
        let conflict = r
            .get("name_conflict")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let prev_revoked = r
            .get("previously_revoked")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut notes = String::new();
        if conflict {
            notes.push_str(" [NAME CONFLICT: pass --as]");
        }
        if prev_revoked {
            notes.push_str(" [PREVIOUSLY REVOKED]");
        }
        println!("{req_id:<26} {name:<18} {url:<26} expires_in={exp}s{notes}");
    }
    0
}

pub fn cmd_approve(argv: &[String], state_dir: &Path) -> i32 {
    let mut target: Option<String> = None;
    let mut code: Option<String> = None;
    let mut fingerprint: Option<String> = None;
    let mut as_name: Option<String> = None;
    let mut as_json = false;

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        let res: Result<(), String> = (|| {
            match k {
                "--code" => code = Some(take_opt_val(argv, &mut i, inline, k)?),
                "--fingerprint" => fingerprint = Some(take_opt_val(argv, &mut i, inline, k)?),
                "--as" => as_name = Some(take_opt_val(argv, &mut i, inline, k)?),
                "--yes" | "-y" => {}
                "--json" => as_json = true,
                "-h" | "--help" => {
                    println!(
                        "usage: locaility node approve <request-id|name> [--code <DDD-DDD>] [--fingerprint <sha256:...>] [--as <node-name>] [--yes] [--json]"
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
                eprintln!("locaility node approve: {msg}");
                return 2;
            }
        }
        i += 1;
    }

    let Some(req_id) = target else {
        eprintln!("locaility node approve: request-id or proposed worker name is required");
        return 2;
    };
    if code.is_none() && fingerprint.is_none() && !as_json && std::io::stdin().is_terminal() {
        let entered = prompt_line("Enter 6-digit SAS pairing code from worker", "");
        if !entered.trim().is_empty() {
            code = Some(entered.trim().to_string());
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
                "code": code,
                "fingerprint": fingerprint,
                "as_name": as_name,
            });
            let url = format!(
                "{gw}/admin/nodes/pairing/{}/approve",
                http_client::url_encode_component(&req_id)
            );
            match rt.block_on(http_client::post_json(&url, &hdrs, &body, 10.0)) {
                Ok((200, resp)) => {
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&resp).unwrap_or_default()
                        );
                    } else {
                        let nm = resp
                            .pointer("/node/name")
                            .and_then(Value::as_str)
                            .unwrap_or(&req_id);
                        println!("approved worker node '{nm}'");
                    }
                    return 0;
                }
                Ok((_, resp)) => {
                    let msg = resp
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .unwrap_or("approval rejected");
                    eprintln!("locaility node approve: {msg}");
                    return 1;
                }
                Err(_) => {}
            }
        }
    }

    let raw_cfg = load_config_json(state_dir);
    let static_nodes: BTreeSet<String> = raw_cfg
        .get("nodes")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let coord_id = match NodeIdentity::load_or_generate(state_dir, IdentityRole::Coordinator) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("locaility node approve: {e}");
            return 1;
        }
    };
    let cfg_path = state_dir.join("config.json");
    let coord_uuid = Config::load(&cfg_path)
        .map(|c| c.host_uuid())
        .unwrap_or_else(|_| crate::slot_identity::deterministic_uuid("host", "local"));

    match approve_pending_in_store(
        state_dir,
        &static_nodes,
        &BTreeSet::new(),
        &req_id,
        code.as_deref(),
        fingerprint.as_deref(),
        as_name.as_deref(),
        &coord_id.id(),
        &coord_uuid,
        &coord_id.fingerprint(),
        None,
        now_u64(),
    ) {
        Ok(approved) => {
            let out = json!({
                "approved": true,
                "node": {
                    "name": approved.name,
                    "url": approved.url,
                    "source": "paired",
                }
            });
            if as_json {
                println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
            } else {
                println!("approved worker node '{}'", approved.name);
            }
            0
        }
        Err(e) => {
            eprintln!("locaility node approve: {e}");
            1
        }
    }
}

pub fn cmd_reject(argv: &[String], state_dir: &Path) -> i32 {
    let mut target: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut as_json = false;

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        let res: Result<(), String> = (|| {
            match k {
                "--reason" => reason = Some(take_opt_val(argv, &mut i, inline, k)?),
                "--json" => as_json = true,
                "-h" | "--help" => {
                    println!(
                        "usage: locaility node reject <request-id|name> [--reason <text>] [--json]"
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
                eprintln!("locaility node reject: {msg}");
                return 2;
            }
        }
        i += 1;
    }

    let Some(req_id) = target else {
        eprintln!("locaility node reject: request-id or proposed worker name is required");
        return 2;
    };

    let cfg = load_local_cfg_or_default(state_dir);
    let gw = gateway_url(&cfg);
    let hdrs = admin_headers(&cfg);
    if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        if rt.block_on(gateway_is_up(&cfg)) {
            let body = json!({ "reason": reason });
            let url = format!(
                "{gw}/admin/nodes/pairing/{}/reject",
                http_client::url_encode_component(&req_id)
            );
            match rt.block_on(http_client::post_json(&url, &hdrs, &body, 10.0)) {
                Ok((200, resp)) => {
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&resp).unwrap_or_default()
                        );
                    } else {
                        println!("rejected pairing request '{req_id}'");
                    }
                    return 0;
                }
                Ok((_, resp)) => {
                    let msg = resp
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .unwrap_or("rejection failed");
                    eprintln!("locaility node reject: {msg}");
                    return 1;
                }
                Err(_) => {}
            }
        }
    }

    match reject_pending_in_store(state_dir, &req_id, reason.as_deref(), now_u64()) {
        Ok(rec) => {
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "rejected": true,
                        "request_id": rec.request_id,
                        "proposed_name": rec.proposed_name,
                    }))
                    .unwrap_or_default()
                );
            } else {
                println!("rejected pairing request '{}'", rec.request_id);
            }
            0
        }
        Err(e) => {
            eprintln!("locaility node reject: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::test_env::unique_temp_dir;
    use crate::lan::pairing::store::{
        load_approved_nodes, register_pending_request, NewPendingInput,
    };
    use std::net::{IpAddr, Ipv4Addr};

    #[test]
    fn cli_node_pending_approve_and_reject_offline_store_roundtrip() {
        let dir = unique_temp_dir("m3-cli-pairing");
        std::fs::write(
            dir.join("config.json"),
            r#"{"gateway":{"port":1},"nodes":{"taken-static":{"url":"https://192.0.2.9:18770"}}}"#,
        )
        .unwrap();
        let wid1 = NodeIdentity::load_or_generate(&dir.join("w1"), IdentityRole::Worker).unwrap();
        let wid2 = NodeIdentity::load_or_generate(&dir.join("w2"), IdentityRole::Worker).unwrap();
        let rand1 = crate::cli_install::role::generate_hex_token_32b().unwrap();
        let rand2 = crate::cli_install::role::generate_hex_token_32b().unwrap();
        let pk = crate::node_transport::sha256(rand1.as_bytes());
        let th = crate::node_transport::sha256(rand2.as_bytes());
        let static_set: BTreeSet<String> = ["taken-static".to_string()].into_iter().collect();

        register_pending_request(
            &dir,
            &static_set,
            &BTreeSet::new(),
            NewPendingInput {
                request_id: "pair_cli_01".into(),
                worker_id: wid1.id(),
                worker_pubkey_b64: wid1.public_key_b64(),
                fingerprint: wid1.fingerprint(),
                proposed_name: "taken-static".into(),
                worker_url: "lan://192.0.2.30:18770".into(),
                version: "0.49.0".into(),
                source_ip: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 30)),
                hardware_summary: json!({"profile": "cpu"}),
                sas_code: "444-555".into(),
                pair_key_material: pk,
                transcript_hash: th,
                now_unix_s: now_u64(),
            },
        )
        .unwrap();

        register_pending_request(
            &dir,
            &static_set,
            &BTreeSet::new(),
            NewPendingInput {
                request_id: "pair_cli_02".into(),
                worker_id: wid2.id(),
                worker_pubkey_b64: wid2.public_key_b64(),
                fingerprint: wid2.fingerprint(),
                proposed_name: "worker-reject-me".into(),
                worker_url: "lan://192.0.2.31:18770".into(),
                version: "0.49.0".into(),
                source_ip: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 31)),
                hardware_summary: json!({"profile": "cpu"}),
                sas_code: "777-888".into(),
                pair_key_material: pk,
                transcript_hash: th,
                now_unix_s: now_u64(),
            },
        )
        .unwrap();

        assert_eq!(cmd_pending(&["--json".into()], &dir), 0);
        // Colliding name without --as fails (exit 1).
        assert_eq!(
            cmd_approve(
                &[
                    "pair_cli_01".into(),
                    "--code".into(),
                    "444-555".into(),
                    "--json".into(),
                ],
                &dir,
            ),
            1
        );
        // Colliding name WITH --as succeeds (exit 0)!
        assert_eq!(
            cmd_approve(
                &[
                    "pair_cli_01".into(),
                    "--code".into(),
                    "444-555".into(),
                    "--as".into(),
                    "worker-approved-cli".into(),
                    "--json".into(),
                ],
                &dir,
            ),
            0
        );
        assert!(load_approved_nodes(&dir).contains_key("worker-approved-cli"));

        // Rejecting second request succeeds (exit 0) and leaves it out of approved_nodes.
        assert_eq!(
            cmd_reject(
                &[
                    "pair_cli_02".into(),
                    "--reason".into(),
                    "untrusted".into(),
                    "--json".into(),
                ],
                &dir,
            ),
            0
        );
        assert!(!load_approved_nodes(&dir).contains_key("worker-reject-me"));
        assert!(list_active_pending(&dir, now_u64()).is_empty());

        // Revoking worker-approved-cli removes it from approved_nodes and writes tombstone.
        assert_eq!(
            cmd_revoke(
                &[
                    "worker-approved-cli".into(),
                    "--in-flight".into(),
                    "drain".into(),
                    "--reason".into(),
                    "retired".into(),
                    "--yes".into(),
                    "--json".into(),
                ],
                &dir,
            ),
            0
        );
        assert!(!load_approved_nodes(&dir).contains_key("worker-approved-cli"));
        assert!(crate::lan::pairing::revocation::is_fingerprint_revoked(
            &dir,
            &wid1.fingerprint()
        ));

        // Worker-side `locaility node leave` drops worker_credentials.json.
        let wdir = dir.join("worker-state");
        crate::lan::pairing::store::save_worker_credentials(
            &wdir,
            &crate::lan::pairing::store::WorkerPairedCredentials {
                node_id: "worker-approved-cli".into(),
                bearer_token: "1".repeat(64),
                signing_key: "2".repeat(64),
                require_signed: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cmd_leave(&["--yes".into(), "--json".into()], &wdir), 0);
        assert!(crate::lan::pairing::store::load_worker_credentials(&wdir).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
