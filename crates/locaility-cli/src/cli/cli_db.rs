// crates/locaility-cli/src/cli/cli_db.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `locaility db <status|backup|compact|reset>` CLI for inspecting SQLite/WAL
//! footprint, taking `0600` online snapshots, compacting pages, and resetting
//! local and configured remote worker databases to zero.

use std::io::{self, BufRead, Write};
use std::path::Path;

use serde_json::{json, Value};

use crate::cli_use::{admin_headers, gateway_is_up, gateway_url};
use crate::config::Config;
use crate::db_ops::{
    backup_databases, compact_databases, inspect_status, reset_databases, DbResetOptions,
};
use crate::http_client;

const DB_USAGE: &str = "locaility db: inspect, back up, compact, or reset SQLite databases.

  locaility db [status] [--include-nodes] [--nodes N1,N2] [--json]
  locaility db backup [--include-nodes] [--nodes N1,N2] [--dry-run] [--json]
  locaility db compact [--include-nodes] [--nodes N1,N2] [--dry-run] [--json]
  locaility db reset [--backup|--no-backup] [--seed-priors|--no-seed-priors] [--no-queue] [--include-nodes] [--nodes N1,N2] [--dry-run] [--yes] [--json]";

fn format_kib(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    }
}

fn confirm_reset_interactive(include_nodes: bool) -> bool {
    let scope = if include_nodes {
        "local and configured remote worker databases"
    } else {
        "local databases"
    };
    eprint!("Reset {scope} to zero? [y/N]: ");
    let _ = io::stderr().flush();
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn print_status_human(payload: &Value) {
    if let Some(loc) = payload.get("local") {
        let total = loc.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
        let u_bytes = loc
            .get("usage_db_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let uw_bytes = loc
            .get("usage_wal_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let q_bytes = loc
            .get("queue_db_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let qw_bytes = loc
            .get("queue_wal_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let av = loc
            .get("auto_vacuum_mode")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let rows = loc.get("total_rows").and_then(Value::as_u64).unwrap_or(0);
        let free = loc
            .get("freelist_count")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        println!(
            "local: total={} (locaility.db={} + wal={}, queue.db={} + wal={}) auto_vacuum={av} freelist_pages={free} rows={rows}",
            format_kib(total),
            format_kib(u_bytes),
            format_kib(uw_bytes),
            format_kib(q_bytes),
            format_kib(qw_bytes),
        );
    }
    if let Some(nodes) = payload.get("nodes").and_then(Value::as_object) {
        for (name, val) in nodes {
            if val.get("ok").and_then(Value::as_bool) == Some(true) {
                let st = val.get("status").unwrap_or(val);
                let total = st.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
                let av = st
                    .get("auto_vacuum_mode")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let rows = st.get("total_rows").and_then(Value::as_u64).unwrap_or(0);
                println!(
                    "node {name}: total={} auto_vacuum={av} rows={rows}",
                    format_kib(total)
                );
            } else {
                println!("node {name}: error={val}");
            }
        }
    }
}

pub fn cmd_db(argv: &[String], state_dir: &Path) -> i32 {
    if argv
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        println!("{DB_USAGE}");
        return 0;
    }

    let (subcmd, start_idx) = match argv.first().map(String::as_str) {
        None => ("status", 0usize),
        Some(s) if s.starts_with('-') => ("status", 0usize),
        Some(s @ ("status" | "backup" | "compact" | "reset")) => (s, 1usize),
        Some(other) => {
            eprintln!("locaility db: unknown subcommand '{other}'\n{DB_USAGE}");
            return 2;
        }
    };

    let mut include_nodes = false;
    let mut explicit_nodes: Vec<String> = Vec::new();
    let mut as_json = false;
    let mut backup = true;
    let mut seed_priors = true;
    let mut include_queue = true;
    let mut dry_run = false;
    let mut yes = false;

    let mut idx = start_idx;
    while idx < argv.len() {
        let arg = argv[idx].as_str();
        let (key, inline) = match arg.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v)),
            _ => (arg, None),
        };
        match key {
            "--include-nodes" => include_nodes = true,
            "--nodes" => {
                let raw = match inline {
                    Some(v) => v.to_string(),
                    None => {
                        idx += 1;
                        let Some(v) = argv.get(idx) else {
                            eprintln!("locaility db: --nodes needs a comma-separated list");
                            return 2;
                        };
                        v.clone()
                    }
                };
                for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    explicit_nodes.push(part.to_string());
                }
            }
            "--json" => as_json = true,
            "--backup" => backup = true,
            "--no-backup" => backup = false,
            "--seed-priors" => seed_priors = true,
            "--no-seed-priors" => seed_priors = false,
            "--no-queue" => include_queue = false,
            "--dry-run" => dry_run = true,
            "--yes" | "-y" => yes = true,
            "-h" | "--help" => {
                println!("{DB_USAGE}");
                return 0;
            }
            other => {
                eprintln!("locaility db: unknown option '{other}'\n{DB_USAGE}");
                return 2;
            }
        }
        idx += 1;
    }

    let has_remote = include_nodes || !explicit_nodes.is_empty();
    if subcmd == "reset" && !dry_run && !yes && (as_json || !confirm_reset_interactive(has_remote))
    {
        eprintln!("locaility db reset: pass --yes to confirm resetting database(s) to zero");
        return 2;
    }

    let cfg_path = state_dir.join("config.json");
    let cfg = Config::load(&cfg_path).unwrap_or_default();
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("locaility db: tokio runtime error: {e}");
            return 1;
        }
    };

    let live_up = rt.block_on(gateway_is_up(&cfg));
    if live_up {
        let base = gateway_url(&cfg);
        let hdrs = admin_headers(&cfg);
        if subcmd == "status" {
            let path = if !explicit_nodes.is_empty() {
                format!("/admin/control/db?nodes={}", explicit_nodes.join(","))
            } else if include_nodes {
                "/admin/control/db?include_nodes=true".to_string()
            } else {
                "/admin/control/db".to_string()
            };
            match rt.block_on(http_client::get_json(&format!("{base}{path}"), &hdrs, 15.0)) {
                Ok((200..=299, val)) => {
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&val).unwrap_or_default());
                    } else {
                        print_status_human(&val);
                    }
                    return 0;
                }
                Ok((code, val)) => {
                    eprintln!("locaility db status: HTTP {code}: {val}");
                    return 1;
                }
                Err(e) => {
                    eprintln!("locaility db status: {e}");
                    return 1;
                }
            }
        }

        let mut body = json!({
            "action": subcmd,
            "backup": backup,
            "seed_priors": seed_priors,
            "include_queue": include_queue,
            "include_nodes": include_nodes,
            "dry_run": dry_run,
        });
        if !explicit_nodes.is_empty() {
            if let Some(obj) = body.as_object_mut() {
                obj.insert("nodes".into(), json!(explicit_nodes));
            }
        }
        match rt.block_on(http_client::post_json(
            &format!("{base}/admin/control/db"),
            &hdrs,
            &body,
            60.0,
        )) {
            Ok((200..=299, val)) => {
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&val).unwrap_or_default());
                } else if dry_run {
                    println!(
                        "locaility db {subcmd} (dry-run): ok={} blocking_locks={}",
                        val.get("ok").and_then(Value::as_bool).unwrap_or(true),
                        val.get("blocking_locks")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len)
                    );
                } else if subcmd == "backup" {
                    let dir = val
                        .pointer("/local/backup_dir")
                        .and_then(Value::as_str)
                        .unwrap_or("-");
                    let sz = val
                        .pointer("/local/total_bytes")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    println!("locaility db backup: local={} ({})", dir, format_kib(sz));
                } else if subcmd == "compact" {
                    print_status_human(&val);
                } else if subcmd == "reset" {
                    let b0 = val
                        .pointer("/local/before_bytes")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let b1 = val
                        .pointer("/local/after_bytes")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let sp = val
                        .pointer("/local/seeded_priors")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    println!(
                        "locaility db reset: local {} -> {} (seeded_priors={sp})",
                        format_kib(b0),
                        format_kib(b1)
                    );
                    if let Some(nodes) = val.get("nodes").and_then(Value::as_object) {
                        for (name, nval) in nodes {
                            let ok = nval.get("ok").and_then(Value::as_bool).unwrap_or(false);
                            let nb1 = nval
                                .pointer("/report/after_bytes")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            println!("  node {name}: ok={ok} after={}", format_kib(nb1));
                        }
                    }
                }
                let ok = val.get("ok").and_then(Value::as_bool).unwrap_or(true);
                return if ok { 0 } else { 1 };
            }
            Ok((code, val)) => {
                eprintln!("locaility db {subcmd}: HTTP {code}: {val}");
                return 1;
            }
            Err(e) => {
                eprintln!("locaility db {subcmd}: {e}");
                return 1;
            }
        }
    }

    if has_remote {
        eprintln!(
            "locaility db: gateway is offline; running on local state directory only (remote nodes skipped)"
        );
    }

    if dry_run && matches!(subcmd, "backup" | "compact" | "reset") {
        let payload = json!({
            "ok": true,
            "dry_run": true,
            "action": subcmd,
            "backup": backup,
            "seed_priors": seed_priors,
        });
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&payload).unwrap_or_default()
            );
        } else {
            println!("locaility db {subcmd} (dry-run): ok=true");
        }
        return 0;
    }

    match subcmd {
        "status" => match inspect_status(state_dir) {
            Ok(st) => {
                let payload = json!({ "local": st, "nodes": {} });
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&payload).unwrap_or_default()
                    );
                } else {
                    print_status_human(&payload);
                }
                0
            }
            Err(e) => {
                eprintln!("locaility db status: {e}");
                1
            }
        },
        "backup" => match backup_databases(state_dir, None) {
            Ok(rec) => {
                let payload = json!({ "ok": true, "action": "backup", "local": rec });
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&payload).unwrap_or_default()
                    );
                } else {
                    println!(
                        "locaility db backup: saved {} ({})",
                        rec.backup_dir,
                        format_kib(rec.total_bytes)
                    );
                }
                0
            }
            Err(e) => {
                eprintln!("locaility db backup: {e}");
                1
            }
        },
        "compact" => match compact_databases(state_dir, &cfg.storage, None) {
            Ok(st) => {
                let payload = json!({ "ok": true, "action": "compact", "local": st });
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&payload).unwrap_or_default()
                    );
                } else {
                    print_status_human(&payload);
                }
                0
            }
            Err(e) => {
                eprintln!("locaility db compact: {e}");
                1
            }
        },
        "reset" => {
            if dry_run {
                let payload = json!({
                    "ok": true,
                    "dry_run": true,
                    "action": "reset",
                    "backup": backup,
                    "seed_priors": seed_priors,
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                );
                return 0;
            }
            let opts = DbResetOptions {
                backup,
                seed_priors,
                include_queue,
            };
            match reset_databases(state_dir, &opts, Some(&cfg), None) {
                Ok(rep) => {
                    let payload = json!({ "ok": true, "action": "reset", "local": rep });
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&payload).unwrap_or_default()
                        );
                    } else {
                        println!(
                            "locaility db reset: {} -> {} (seeded_priors={})",
                            format_kib(rep.before_bytes),
                            format_kib(rep.after_bytes),
                            rep.seeded_priors
                        );
                    }
                    0
                }
                Err(e) => {
                    eprintln!("locaility db reset: {e}");
                    1
                }
            }
        }
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::cmd_db;
    use crate::db_ops::inspect_status;
    use crate::usage::{UsageDb, UsageRecord};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "locaility-cli-db-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp cli_db dir");
        dir
    }

    #[test]
    fn cli_db_requires_yes_for_non_interactive_reset_and_supports_offline_lifecycle() {
        let dir = temp_dir("offline");
        fs::write(
            dir.join("config.json"),
            r#"{"schema_version":1,"gateway":{"host":"127.0.0.1","port":1},"models":{"qwen3-4b":{"memory_gib":4.6}}}"#,
        )
        .unwrap();
        let usage = UsageDb::new(&dir).unwrap();
        assert!(usage.append_sync(&UsageRecord {
            model: Some("qwen3-4b".into()),
            ..Default::default()
        }));
        drop(usage);

        // Missing --yes in non-TTY / automated invocation must refuse with exit code 2.
        assert_eq!(cmd_db(&["reset".into(), "--json".into()], &dir), 2);
        assert_eq!(
            inspect_status(&dir)
                .unwrap()
                .table_rows
                .get("usage")
                .copied(),
            Some(1)
        );

        // status, backup, compact, and confirmed reset --yes all exit 0.
        assert_eq!(cmd_db(&["status".into(), "--json".into()], &dir), 0);
        assert_eq!(cmd_db(&["backup".into(), "--json".into()], &dir), 0);
        assert_eq!(cmd_db(&["compact".into(), "--json".into()], &dir), 0);
        assert_eq!(
            cmd_db(
                &[
                    "reset".into(),
                    "--backup".into(),
                    "--seed-priors".into(),
                    "--yes".into(),
                    "--json".into()
                ],
                &dir
            ),
            0
        );
        let after = inspect_status(&dir).unwrap();
        assert_eq!(after.table_rows.get("usage").copied(), Some(0));
        assert_eq!(after.table_rows.get("model_scorecards").copied(), Some(1));
        assert_eq!(after.auto_vacuum_mode, "incremental");
        let _ = fs::remove_dir_all(&dir);
    }
}
