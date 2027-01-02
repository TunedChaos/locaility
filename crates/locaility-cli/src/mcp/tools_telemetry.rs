// crates/locaility-cli/src/mcp/tools_telemetry.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! MCP tool `locaility_telemetry`: telemetry and diagnostics surface covering
//! energy status/history, monitor crash/OOM forensics, git review packets, and
//! benchmark history. Never writes to stdout.

use std::path::Path;

use rusqlite::types::ValueRef;
use serde_json::{json, Value};

use super::tools::{tool_err, tool_ok};

pub fn definitions() -> Value {
    json!([
        {
            "name": "locaility_telemetry",
            "description": "Inspect energy power draw/generation/UPS status and history, crash/OOM monitor samples and events, compact markdown git review packets, local benchmark run history, and empirical bandit model scorecards.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "energy_status",
                            "energy_history",
                            "monitor_status",
                            "monitor_events",
                            "monitor_around",
                            "review_packet",
                            "bench_history",
                            "scorecards"
                        ],
                        "description": "Operation to run (default: 'energy_status')."
                    },
                    "range": {
                        "type": "string",
                        "description": "Energy range: today|24h|7d|30d (default: '24h')."
                    },
                    "around": {
                        "type": "string",
                        "description": "Monitor forensics anchor time: now, latest, -10m, epoch, or ISO 8601 (default: 'latest')."
                    },
                    "before_s": {
                        "type": "integer",
                        "description": "Seconds before anchor for monitor_around (default: 300)."
                    },
                    "after_s": {
                        "type": "integer",
                        "description": "Seconds after anchor for monitor_around (default: 60)."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Row limit for monitor events or bench_history (default: 20)."
                    },
                    "repo_dir": {
                        "type": "string",
                        "description": "Git repository path for review_packet (default: '.')."
                    },
                    "base": {
                        "type": "string",
                        "description": "Git base ref for review_packet (default: 'HEAD')."
                    },
                    "audit": {
                        "type": "string",
                        "enum": ["auto", "always", "off"],
                        "description": "Cross-model diff audit policy for review_packet (default: 'auto')."
                    },
                    "risk": {
                        "type": "boolean",
                        "description": "Legacy alias for audit='always' on review_packet."
                    },
                    "author_model": {
                        "type": "string",
                        "description": "Optional author model name to exclude when selecting a distinct critic on review_packet."
                    },
                    "role": {
                        "type": "string",
                        "description": "Optional role filter for bench_history."
                    },
                    "node": {
                        "type": "string",
                        "description": "Optional node_id filter for action='scorecards'."
                    },
                    "model": {
                        "type": "string",
                        "description": "Optional model_id filter for action='scorecards'."
                    },
                    "tier": {
                        "type": "string",
                        "description": "Optional task_tier filter (small|medium|large) for action='scorecards'."
                    }
                },
                "additionalProperties": false
            }
        }
    ])
}

pub async fn call(name: &str, args: &Value, state_dir: &Path) -> Option<Value> {
    if name != "locaility_telemetry" {
        return None;
    }
    let state = state_dir.to_path_buf();
    let args_owned = args.clone();
    Some(
        tokio::task::spawn_blocking(move || call_telemetry(&args_owned, &state))
            .await
            .unwrap_or_else(|e| tool_err(format!("telemetry task failed: {e}"))),
    )
}

fn call_telemetry(args: &Value, state_dir: &Path) -> Value {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("energy_status");
    match action {
        "energy_status" | "energy_history" => energy_payload(args, state_dir),
        "monitor_status" | "monitor_events" | "monitor_around" => monitor_payload(args, state_dir),
        "review_packet" => review_packet(args, state_dir),
        "bench_history" => bench_history(args, state_dir),
        "scorecards" => scorecards_payload(args, state_dir),
        other => tool_err(format!("unknown action '{other}'")),
    }
}

fn open_db(state_dir: &Path) -> Result<rusqlite::Connection, String> {
    let path = state_dir.join("locaility.db");
    if path.exists() {
        rusqlite::Connection::open(&path).map_err(|e| format!("open {}: {e}", path.display()))
    } else {
        rusqlite::Connection::open_in_memory().map_err(|e| format!("in-memory db: {e}"))
    }
}

fn energy_payload(args: &Value, state_dir: &Path) -> Value {
    let range = args.get("range").and_then(Value::as_str).unwrap_or("24h");
    let conn = match open_db(state_dir) {
        Ok(c) => c,
        Err(e) => return tool_err(e),
    };
    if let Err(e) = crate::energy::migrate(&conn) {
        return tool_err(format!("energy migration failed: {e}"));
    }
    let ecfg = crate::energy::load_config(Some(&state_dir.join("config.json")));
    match crate::energy::build_payload(&conn, &ecfg, range, crate::monitor::now_epoch(), state_dir)
    {
        Ok(v) => tool_ok(serde_json::to_string(&v).unwrap_or_default()),
        Err(e) => tool_err(e),
    }
}

fn monitor_payload(args: &Value, state_dir: &Path) -> Value {
    let around = args
        .get("around")
        .and_then(Value::as_str)
        .unwrap_or("latest");
    let before_s = args
        .get("before_s")
        .and_then(Value::as_i64)
        .filter(|&v| v >= 0)
        .unwrap_or(300);
    let after_s = args
        .get("after_s")
        .and_then(Value::as_i64)
        .filter(|&v| v >= 0)
        .unwrap_or(60);
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
    let conn = match open_db(state_dir) {
        Ok(c) => c,
        Err(e) => return tool_err(e),
    };
    if let Err(e) = crate::monitor::migrate(&conn) {
        return tool_err(format!("monitor migration failed: {e}"));
    }
    let mcfg = crate::monitor::load_config_state(state_dir);
    match crate::monitor::build_payload(
        &conn,
        &mcfg,
        around,
        before_s,
        after_s,
        limit,
        crate::monitor::now_epoch(),
    ) {
        Ok(v) => tool_ok(serde_json::to_string(&v).unwrap_or_default()),
        Err(e) => tool_err(e),
    }
}

fn review_packet(args: &Value, state_dir: &Path) -> Value {
    let repo_dir = args.get("repo_dir").and_then(Value::as_str).unwrap_or(".");
    let base = args.get("base").and_then(Value::as_str).unwrap_or("HEAD");
    let author_model = args
        .get("author_model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mode = if let Some(raw) = args.get("audit").and_then(Value::as_str) {
        match crate::cli_review::audit::AuditMode::parse(raw) {
            Some(m) => m,
            None => {
                return tool_err(format!(
                    "invalid audit mode '{raw}' (use 'auto', 'always', or 'off')"
                ));
            }
        }
    } else if args.get("risk").and_then(Value::as_bool) == Some(true) {
        crate::cli_review::audit::AuditMode::Always
    } else {
        crate::cli_review::audit::AuditMode::Auto
    };
    match crate::cli_review::build_packet_with_audit(
        Path::new(repo_dir),
        base,
        state_dir,
        mode,
        author_model,
    ) {
        Ok(markdown) => tool_ok(
            serde_json::to_string(&json!({"base": base, "markdown": markdown})).unwrap_or_default(),
        ),
        Err(e) => tool_err(e),
    }
}

fn bench_history(args: &Value, state_dir: &Path) -> Value {
    let role = args
        .get("role")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let limit = args
        .get("limit")
        .and_then(Value::as_i64)
        .filter(|&v| v > 0)
        .unwrap_or(20);
    let db = state_dir.join("locaility.db");
    let mut benchmarks = Vec::new();
    let mut speed_benchmarks = Vec::new();
    if db.exists() {
        if let Ok(conn) = rusqlite::Connection::open(&db) {
            benchmarks = query_table_rows(&conn, "benchmarks", "ts", role, limit);
            speed_benchmarks =
                query_table_rows(&conn, "speed_benchmarks", "measured_at", None, limit);
        }
    }
    tool_ok(
        serde_json::to_string(&json!({
            "benchmarks": benchmarks,
            "speed_benchmarks": speed_benchmarks,
        }))
        .unwrap_or_default(),
    )
}

fn query_table_rows(
    conn: &rusqlite::Connection,
    table: &str,
    order_col: &str,
    role: Option<&str>,
    limit: i64,
) -> Vec<Value> {
    let sql = if role.is_some() {
        format!("SELECT * FROM {table} WHERE role = ?1 ORDER BY {order_col} DESC LIMIT ?2")
    } else {
        format!("SELECT * FROM {table} ORDER BY {order_col} DESC LIMIT ?1")
    };
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let cols: Vec<String> = stmt.column_names().map(str::to_string).collect();
    let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        let mut obj = serde_json::Map::new();
        for (idx, col) in cols.iter().enumerate() {
            let val = match row.get_ref(idx)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(i) => json!(i),
                ValueRef::Real(f) => json!(f),
                ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                ValueRef::Blob(b) => json!(b.len()),
            };
            obj.insert(col.clone(), val);
        }
        Ok(Value::Object(obj))
    };
    let iter = if let Some(r) = role {
        stmt.query_map(rusqlite::params![r, limit], map_row)
    } else {
        stmt.query_map(rusqlite::params![limit], map_row)
    };
    match iter {
        Ok(rows) => rows.flatten().collect(),
        Err(_) => Vec::new(),
    }
}

fn scorecards_payload(args: &Value, state_dir: &Path) -> Value {
    let limit = args
        .get("limit")
        .and_then(Value::as_i64)
        .filter(|&v| v > 0)
        .unwrap_or(50);
    let node_filter = args
        .get("node")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let model_filter = args
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let tier_filter = args
        .get("tier")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let conn_opt = match crate::scorecard::store::open_readonly(state_dir) {
        Ok(c) => c,
        Err(e) => return tool_err(e),
    };
    let mut rows = Vec::new();
    if let Some(conn) = conn_opt {
        for raw in query_table_rows(&conn, "model_scorecards", "updated_at", None, 500) {
            if let Some(nf) = node_filter {
                if raw.get("node_id").and_then(Value::as_str) != Some(nf) {
                    continue;
                }
            }
            if let Some(mf) = model_filter {
                if raw.get("model_id").and_then(Value::as_str) != Some(mf) {
                    continue;
                }
            }
            if let Some(tf) = tier_filter {
                if raw
                    .get("task_tier")
                    .and_then(Value::as_str)
                    .is_none_or(|v| !v.eq_ignore_ascii_case(tf))
                {
                    continue;
                }
            }
            let mut row = raw;
            let alpha = row.get("alpha").and_then(Value::as_f64).unwrap_or(2.5);
            let beta = row.get("beta").and_then(Value::as_f64).unwrap_or(2.5);
            let sum = (alpha + beta).max(1e-6);
            let total_runs = row.get("total_runs").and_then(Value::as_u64).unwrap_or(0);
            let escalations = row.get("escalations").and_then(Value::as_u64).unwrap_or(0);
            if let Some(obj) = row.as_object_mut() {
                obj.insert("posterior_mean".to_string(), json!(alpha / sum));
                obj.insert("effective_samples".to_string(), json!(sum));
                obj.insert(
                    "escalation_rate".to_string(),
                    json!(if total_runs > 0 {
                        (escalations as f64) / (total_runs as f64)
                    } else {
                        0.0
                    }),
                );
            }
            rows.push(row);
            if rows.len() >= limit as usize {
                break;
            }
        }
    }
    tool_ok(serde_json::to_string(&json!({ "scorecards": rows })).unwrap_or_default())
}
