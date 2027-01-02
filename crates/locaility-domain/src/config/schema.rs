// crates/locaility-domain/src/config/schema.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Frozen public interface versions and `locaility.db` multi-subsystem schema
//! migrations (issue #13).

use rusqlite::{params, Connection};

use crate::clock;

pub use locaility_core::schema::*;

const HISTORY_SCHEMA_VERSION: i64 = 2;

/// Apply additive dashboard history schema migrations (`resource_samples`,
/// `effort_events`, `cloud_usage`, and `usage` detail columns).
pub fn migrate_history_tables(conn: &Connection) -> Result<(), String> {
    for (col, ty) in [
        ("ttft_ms", "INTEGER"),
        ("rounds", "INTEGER"),
        ("task_id", "TEXT"),
        ("clean_first_pass", "INTEGER"),
        ("cached_prompt_tokens", "INTEGER"),
        ("is_retry", "INTEGER"),
    ] {
        if !has_column(conn, "usage", col) {
            conn.execute(&format!("ALTER TABLE usage ADD COLUMN {col} {ty}"), [])
                .map_err(|e| format!("migration add usage.{col}: {e}"))?;
        }
    }
    let _ = conn.execute(
        "CREATE INDEX IF NOT EXISTS usage_task ON usage (task_id)",
        [],
    );
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS resource_samples (
  ts INTEGER PRIMARY KEY,
  queue_depth INTEGER NOT NULL DEFAULT 0,
  in_flight INTEGER NOT NULL DEFAULT 0,
  ram_total_gib REAL, ram_avail_gib REAL,
  vram_total_gib REAL, vram_free_gib REAL,
  cpu_pct REAL
);
CREATE TABLE IF NOT EXISTS effort_events (
  id INTEGER PRIMARY KEY,
  ts TEXT NOT NULL,
  task_id TEXT,
  agent TEXT,
  rounds INTEGER,
  clean_first_pass INTEGER,
  tokens INTEGER,
  wall_ms INTEGER
);
CREATE INDEX IF NOT EXISTS effort_ts ON effort_events (ts);",
    )
    .map_err(|e| format!("migration tables: {e}"))?;
    conn.execute_batch(crate::usage::CLOUD_USAGE_DDL)
        .map_err(|e| format!("migration cloud_usage: {e}"))?;
    if !has_column(conn, "cloud_usage", "escalation") {
        conn.execute(
            "ALTER TABLE cloud_usage ADD COLUMN escalation INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|e| format!("migration add cloud_usage.escalation: {e}"))?;
    }
    let current: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_version",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if current < HISTORY_SCHEMA_VERSION {
        conn.execute("DELETE FROM schema_version", [])
            .and_then(|_| {
                conn.execute(
                    "INSERT INTO schema_version (version) VALUES (?)",
                    params![HISTORY_SCHEMA_VERSION],
                )
            })
            .map_err(|e| format!("migration version: {e}"))?;
    }
    Ok(())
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
pub fn migrate_usage_db(conn: &Connection) -> Result<i64, String> {
    let existing = read_db_schema_version(conn)?;
    if existing > USAGE_DB_SCHEMA_VERSION {
        return Err(format!(
            "locaility.db schema_version {existing} is newer than supported version {USAGE_DB_SCHEMA_VERSION}; upgrade LocAIlity or see docs/migrations.md"
        ));
    }

    backfill_legacy_usage_columns(conn)?;

    conn.execute_batch(&crate::usage::schema())
        .map_err(|e| format!("usage schema failed: {e}"))?;
    conn.execute_batch(SCHEMA_MIGRATIONS_DDL)
        .map_err(|e| format!("schema_migrations DDL failed: {e}"))?;

    migrate_history_tables(conn)?;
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

    crate::usage::bench::reset_retry_counters_once(conn)?;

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

#[cfg(test)]
#[path = "schema_tests.rs"]
mod tests;
