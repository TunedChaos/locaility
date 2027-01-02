// crates/locaility-core/src/config/schema_core.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Frozen public interface versions, config/queue.db schema migrations, and
//! `/admin` HTTP API version negotiation primitives.

use axum::http::header::{HeaderName, HeaderValue};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

use crate::clock;
use crate::error::GatewayError;

pub const CONFIG_SCHEMA_VERSION: u32 = 1;
pub const USAGE_DB_SCHEMA_VERSION: i64 = 4;
pub const QUEUE_DB_SCHEMA_VERSION: i64 = 1;
pub const ADMIN_API_VERSION: u32 = 1;
pub const CLI_CONTRACT_VERSION: u32 = 1;
pub const MCP_CONTRACT_VERSION: u32 = 1;
pub const ADMIN_API_VERSION_HEADER: &str = "x-locaility-api-version";

const ADMIN_API_HEADER_NAME: HeaderName = HeaderName::from_static(ADMIN_API_VERSION_HEADER);

pub const SCHEMA_MIGRATIONS_DDL: &str = "
CREATE TABLE IF NOT EXISTS schema_migrations (
  version INTEGER PRIMARY KEY,
  applied_at TEXT NOT NULL,
  description TEXT NOT NULL
);
";

pub fn validate_config_schema_version(value: &Value) -> Result<u32, String> {
    let Some(obj) = value.as_object() else {
        return Err("config root must be a JSON/TOML object".to_string());
    };
    let Some(raw) = obj.get("schema_version") else {
        return Ok(0);
    };
    if raw.is_null() {
        return Ok(0);
    }
    let Some(n) = raw.as_u64() else {
        return Err(format!(
            "config schema_version must be a non-negative integer (supported: 0 or {CONFIG_SCHEMA_VERSION})"
        ));
    };
    let ver = u32::try_from(n).unwrap_or(u32::MAX);
    if ver > CONFIG_SCHEMA_VERSION {
        return Err(format!(
            "config schema_version {ver} is newer than supported version {CONFIG_SCHEMA_VERSION}; upgrade LocAIlity or see docs/migrations.md"
        ));
    }
    Ok(ver)
}

pub fn stamp_config_schema_version(value: &mut Value) {
    if let Some(obj) = value.as_object_mut() {
        obj.insert("schema_version".to_string(), json!(CONFIG_SCHEMA_VERSION));
    }
}

pub fn read_db_schema_version(conn: &Connection) -> Result<i64, String> {
    let has_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("cannot inspect schema_version table: {e}"))?;
    if has_table == 0 {
        return Ok(0);
    }
    let v: Option<i64> = conn
        .query_row("SELECT MAX(version) FROM schema_version", [], |r| r.get(0))
        .map_err(|e| format!("cannot read schema_version: {e}"))?;
    Ok(v.unwrap_or(0))
}

pub fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![table],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0)
        > 0
}

pub fn has_column(conn: &Connection, table: &str, column: &str) -> bool {
    conn.prepare(&format!("PRAGMA table_info({table})"))
        .and_then(|mut st| {
            let names: Vec<String> = st
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(Result::ok)
                .collect();
            Ok(names.iter().any(|n| n == column))
        })
        .unwrap_or(false)
}

pub fn migrate_queue_db(conn: &Connection) -> Result<i64, String> {
    let existing = read_db_schema_version(conn)?;
    if existing > QUEUE_DB_SCHEMA_VERSION {
        return Err(format!(
            "queue.db schema_version {existing} is newer than supported version {QUEUE_DB_SCHEMA_VERSION}; upgrade LocAIlity or see docs/migrations.md"
        ));
    }
    if table_exists(conn, "queue_entries") {
        for (col, ty) in [
            ("prompt_uuid", "TEXT"),
            ("retry_count", "INTEGER NOT NULL DEFAULT 0"),
            ("replay_body", "TEXT"),
            ("retry_output", "TEXT"),
        ] {
            if !has_column(conn, "queue_entries", col) {
                conn.execute(
                    &format!("ALTER TABLE queue_entries ADD COLUMN {col} {ty}"),
                    [],
                )
                .map_err(|e| format!("queue.db migration add column {col}: {e}"))?;
            }
        }
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_queue_prompt_uuid ON queue_entries (prompt_uuid);",
        )
        .map_err(|e| format!("queue.db prompt_uuid index failed: {e}"))?;
    }
    conn.execute_batch(SCHEMA_MIGRATIONS_DDL)
        .map_err(|e| format!("queue.db schema_migrations DDL failed: {e}"))?;
    if existing < QUEUE_DB_SCHEMA_VERSION {
        conn.execute(
            "INSERT OR REPLACE INTO schema_version (id, version) VALUES (1, ?1)",
            params![QUEUE_DB_SCHEMA_VERSION],
        )
        .map_err(|e| format!("cannot update queue.db schema_version: {e}"))?;
    }
    let now = clock::utc_now_iso();
    conn.execute(
        "INSERT OR IGNORE INTO schema_migrations (version, applied_at, description) VALUES (1, ?1, ?2)",
        params![now, "frozen v1 durable queue_entries store"],
    )
    .map_err(|e| format!("queue.db schema_migrations insert failed: {e}"))?;
    Ok(QUEUE_DB_SCHEMA_VERSION)
}

pub fn is_admin_path(path: &str) -> bool {
    path == "/admin" || path.starts_with("/admin/")
}

pub fn parse_requested_admin_api_version(headers: &HeaderMap) -> Result<u32, String> {
    let Some(raw_val) = headers.get(ADMIN_API_VERSION_HEADER) else {
        return Ok(ADMIN_API_VERSION);
    };
    let raw = raw_val
        .to_str()
        .map(str::trim)
        .map_err(|_| "malformed X-LOCAILITY-API-Version header".to_string())?;
    if raw.is_empty() {
        return Ok(ADMIN_API_VERSION);
    }
    match raw.parse::<u32>() {
        Ok(v) if v == ADMIN_API_VERSION => Ok(v),
        _ => Err(format!(
            "unsupported X-LOCAILITY-API-Version '{raw}'; supported versions: [{ADMIN_API_VERSION}] (see docs/migrations.md)"
        )),
    }
}

pub fn check_admin_api_request(path: &str, headers: &HeaderMap) -> Option<Response> {
    if !is_admin_path(path) {
        return None;
    }
    if let Err(msg) = parse_requested_admin_api_version(headers) {
        let mut resp = GatewayError {
            status: StatusCode::BAD_REQUEST,
            code: "unsupported_api_version",
            err_type: "invalid_request_error",
            retry_after: None,
            message: msg,
            capacity: None,
            cancel_reason: None,
        }
        .into_response();
        apply_admin_api_version_header(&mut resp);
        return Some(resp);
    }
    None
}

pub fn apply_admin_api_version_header(response: &mut Response) {
    if let Ok(v) = HeaderValue::from_str(&ADMIN_API_VERSION.to_string()) {
        response.headers_mut().insert(ADMIN_API_HEADER_NAME, v);
    }
}

pub fn interface_versions_json(app_version: &str) -> Value {
    json!({
        "version": app_version,
        "api_version": ADMIN_API_VERSION,
        "supported_api_versions": [ADMIN_API_VERSION],
        "config_schema_version": CONFIG_SCHEMA_VERSION,
        "usage_db_schema_version": USAGE_DB_SCHEMA_VERSION,
        "queue_db_schema_version": QUEUE_DB_SCHEMA_VERSION,
        "cli_contract_version": CLI_CONTRACT_VERSION,
        "mcp_contract_version": MCP_CONTRACT_VERSION,
    })
}
