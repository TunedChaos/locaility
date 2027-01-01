// gateway/src/config/schema.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Frozen public interface versions, config/database schema migrations, and
//! `/admin` HTTP API version negotiation (issue #13).
//!
//! Single source of truth for the six frozen interface contracts:
//! - `CONFIG_SCHEMA_VERSION` (`config.json` / `config.toml`)
//! - `USAGE_DB_SCHEMA_VERSION` (`locaility.db`)
//! - `QUEUE_DB_SCHEMA_VERSION` (`queue.db`)
//! - `ADMIN_API_VERSION` (`/admin/*` HTTP API + `X-LOCAILITY-API-Version`)
//! - `CLI_CONTRACT_VERSION` (multi-call binary names, subcommands, and flags)
//! - `MCP_CONTRACT_VERSION` (stdio JSON-RPC 2.0 tool catalog)

use axum::extract::State;
use axum::http::header::{HeaderName, HeaderValue};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

use crate::clock;
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::state::AppState;

/// Current frozen config schema version (`schema_version` in `config.json`/`config.toml`).
pub const CONFIG_SCHEMA_VERSION: u32 = 1;

/// Current frozen `locaility.db` SQLite schema version.
pub const USAGE_DB_SCHEMA_VERSION: i64 = 4;

/// Current frozen `queue.db` SQLite schema version.
pub const QUEUE_DB_SCHEMA_VERSION: i64 = 1;

/// Current frozen `/admin/*` HTTP API major version.
pub const ADMIN_API_VERSION: u32 = 1;

/// Current frozen CLI contract major version.
pub const CLI_CONTRACT_VERSION: u32 = 1;

/// Current frozen MCP tool catalog major version.
pub const MCP_CONTRACT_VERSION: u32 = 1;

/// HTTP header carrying the `/admin/*` API version on requests and responses.
pub const ADMIN_API_VERSION_HEADER: &str = "x-locaility-api-version";

const ADMIN_API_HEADER_NAME: HeaderName = HeaderName::from_static(ADMIN_API_VERSION_HEADER);

const SCHEMA_MIGRATIONS_DDL: &str = "
CREATE TABLE IF NOT EXISTS schema_migrations (
  version INTEGER PRIMARY KEY,
  applied_at TEXT NOT NULL,
  description TEXT NOT NULL
);
";

// ---------------------------------------------------------------------------
// Config schema versioning
// ---------------------------------------------------------------------------

/// Validate the optional top-level `schema_version` field in a parsed config
/// document. Missing or `null` represents a legacy unversioned `0.x` config
/// (`Ok(0)`), which is normalized transparently in memory to
/// `CONFIG_SCHEMA_VERSION`. Any version newer than `CONFIG_SCHEMA_VERSION` or
/// any non-integer value is rejected before startup.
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

/// Stamp `"schema_version": CONFIG_SCHEMA_VERSION` onto a config JSON object
/// before writing it to disk (used by `locaility install` and `locaility update`).
pub fn stamp_config_schema_version(value: &mut Value) {
    if let Some(obj) = value.as_object_mut() {
        obj.insert("schema_version".to_string(), json!(CONFIG_SCHEMA_VERSION));
    }
}

// ---------------------------------------------------------------------------
// SQLite database schema versioning and migrations
// ---------------------------------------------------------------------------

/// Read `MAX(version)` from `schema_version` when the table exists, else `0`.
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

/// True when `table` exists in `conn`.
fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![table],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0)
        > 0
}

/// True when `column` exists on `table` in `conn`.
fn has_column(conn: &Connection, table: &str, column: &str) -> bool {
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

/// Backfill any missing columns on a pre-freeze `0.x` `usage` table BEFORE
/// `CREATE INDEX` runs on `model`, `agent`, or `task_id`.
fn backfill_legacy_usage_columns(conn: &Connection) -> Result<(), String> {
    if !table_exists(conn, "usage") {
        return Ok(());
    }
    for (col, ty) in [
        ("agent", "TEXT NOT NULL DEFAULT 'unknown'"),
        ("tag", "TEXT"),
        ("model", "TEXT"),
        ("slot", "TEXT"),
        ("endpoint", "TEXT"),
        ("status", "INTEGER"),
        ("outcome", "TEXT"),
        ("prompt_tokens", "INTEGER"),
        ("completion_tokens", "INTEGER"),
        ("queue_ms", "INTEGER"),
        ("latency_ms", "INTEGER"),
        ("stream", "INTEGER NOT NULL DEFAULT 0"),
        ("reason", "TEXT"),
        ("ttft_ms", "INTEGER"),
        ("rounds", "INTEGER"),
        ("task_id", "TEXT"),
        ("clean_first_pass", "INTEGER"),
        ("cached_prompt_tokens", "INTEGER"),
        ("is_retry", "INTEGER"),
    ] {
        if !has_column(conn, "usage", col) {
            conn.execute(&format!("ALTER TABLE usage ADD COLUMN {col} {ty}"), [])
                .map_err(|e| format!("legacy usage migration add column {col}: {e}"))?;
        }
    }
    Ok(())
}

/// Apply all ordered additive migrations to `<state_dir>/locaility.db` and
/// advance `schema_version` to `USAGE_DB_SCHEMA_VERSION`.
///
/// Rejects databases whose `schema_version` exceeds `USAGE_DB_SCHEMA_VERSION`
/// so an older binary never corrupts or downgrades a newer state database.
pub fn migrate_usage_db(conn: &Connection) -> Result<i64, String> {
    let existing = read_db_schema_version(conn)?;
    if existing > USAGE_DB_SCHEMA_VERSION {
        return Err(format!(
            "locaility.db schema_version {existing} is newer than supported version {USAGE_DB_SCHEMA_VERSION}; upgrade LocAIlity or see docs/migrations.md"
        ));
    }

    // Backfill columns on pre-freeze 0.x usage tables before creating indexes.
    backfill_legacy_usage_columns(conn)?;

    // Ensure base tables (`schema_version`, `usage`, `cloud_usage`, `task_holds`, `task_queue`).
    conn.execute_batch(&crate::usage::schema())
        .map_err(|e| format!("usage schema failed: {e}"))?;
    conn.execute_batch(SCHEMA_MIGRATIONS_DDL)
        .map_err(|e| format!("schema_migrations DDL failed: {e}"))?;

    // Run subsystem additive migrations (idempotent column backfills and tables).
    crate::history::migrate(conn)?;
    crate::monitor::migrate(conn)?;
    crate::energy::migrate(conn)?;
    crate::scorecard::store::migrate(conn)?;
    crate::scorecard::harness_store::migrate(conn)?;
    crate::scorecard::facet_store::migrate(conn)?;
    crate::scorecard::joint_arm_store::migrate(conn)?;
    conn.execute_batch(crate::bench::store::BENCHMARKS_SCHEMA)
        .map_err(|e| format!("benchmarks migration failed: {e}"))?;
    conn.execute_batch(crate::bench::speed_store::SPEED_BENCHMARKS_SCHEMA)
        .map_err(|e| format!("speed_benchmarks migration failed: {e}"))?;
    conn.execute_batch(crate::finder::actions::DOWNLOADS_SCHEMA)
        .map_err(|e| format!("downloads migration failed: {e}"))?;

    // One-time data fix: reset the retry counters (rounds / is_retry) on
    // existing rows after backing up the database. Usage rows are kept.
    crate::usage::bench::reset_retry_counters_once(conn)?;

    // Record ordered migration milestones in `schema_migrations` (idempotent).
    let now = clock::utc_now_iso();
    for (ver, desc) in [
        (1_i64, "initial usage table and indexes"),
        (
            2_i64,
            "dashboard history, effort_events, resource_samples, cloud_usage, and usage detail columns",
        ),
        (
            3_i64,
            "frozen v1 interface schema: task_holds, task_queue, monitor, energy, benchmarks, downloads, and schema_migrations",
        ),
        (
            4_i64,
            "joint model-harness scorecards table for dynamic auto-harness routing",
        ),
    ] {
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at, description) VALUES (?1, ?2, ?3)",
            params![ver, now, desc],
        )
        .map_err(|e| format!("schema_migrations insert v{ver} failed: {e}"))?;
    }

    let after = read_db_schema_version(conn)?;
    if after < USAGE_DB_SCHEMA_VERSION {
        conn.execute("DELETE FROM schema_version", [])
            .and_then(|_| {
                conn.execute(
                    "INSERT INTO schema_version (version) VALUES (?1)",
                    params![USAGE_DB_SCHEMA_VERSION],
                )
            })
            .map_err(|e| format!("cannot update locaility.db schema_version: {e}"))?;
    }
    Ok(USAGE_DB_SCHEMA_VERSION)
}

/// Validate and migrate `<state_dir>/queue.db` to `QUEUE_DB_SCHEMA_VERSION`,
/// rejecting databases newer than this binary supports and recording v1 in
/// `schema_migrations`.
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

// ---------------------------------------------------------------------------
// /admin HTTP API version negotiation and discovery
// ---------------------------------------------------------------------------

/// True when `path` is part of the versioned `/admin` HTTP API surface.
pub fn is_admin_path(path: &str) -> bool {
    path == "/admin" || path.starts_with("/admin/")
}

/// Validate an optional `X-LOCAILITY-API-Version` request header.
/// Absent or empty defaults to `ADMIN_API_VERSION`. Unsupported versions return
/// an error so the caller gets HTTP 400 `unsupported_api_version`.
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

/// Check the `X-LOCAILITY-API-Version` request header for `/admin/*` routes.
/// Returns `Some(Response)` (HTTP 400 with `X-LOCAILITY-API-Version` attached)
/// when the client requests an unsupported API version.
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

/// Attach `X-LOCAILITY-API-Version: <ADMIN_API_VERSION>` to a response.
pub fn apply_admin_api_version_header(response: &mut Response) {
    if let Ok(v) = HeaderValue::from_str(&ADMIN_API_VERSION.to_string()) {
        response.headers_mut().insert(ADMIN_API_HEADER_NAME, v);
    }
}

/// Machine-readable interface version summary returned by `GET /admin/version`
/// and embedded in `locaility version --json`.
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

/// `GET /admin/version`: returns the gateway release version and all frozen
/// public interface contract versions. Follows standard admin auth.
pub async fn admin_version(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    json_response(
        StatusCode::OK,
        &interface_versions_json(crate::admin::VERSION),
    )
}

#[cfg(test)]
#[path = "schema_tests.rs"]
mod tests;
