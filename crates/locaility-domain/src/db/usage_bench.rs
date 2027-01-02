// crates/locaility-domain/src/db/usage_bench.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Benchmark traffic classification and the one-time retry counter reset.

use std::path::Path;

use rusqlite::{params, Connection};

/// SQL predicate for benchmark traffic: the built-in bench agent, the
/// bench-cloud comparison script, and any task id tagged bench-* or
/// locaility-bench* (bench-cloud, bench calibrate, bench speed, bench-ab).
/// Benchmark rows stay in usage totals and energy, but are left out of the
/// savings estimate and the retry stats and reported on their own line.
pub const BENCHMARK_SQL: &str = "(COALESCE(agent, '') IN ('locaility-bench', 'bench-cloud') \
     OR COALESCE(task_id, '') LIKE 'bench-%' \
     OR COALESCE(task_id, '') LIKE 'locaility-bench%')";

/// Rust mirror of [BENCHMARK_SQL] for row-by-row summaries.
pub fn is_benchmark_traffic(agent: Option<&str>, task_id: Option<&str>) -> bool {
    let agent = agent.unwrap_or("");
    let task = task_id.unwrap_or("");
    agent == "locaility-bench"
        || agent == "bench-cloud"
        || task.starts_with("bench-")
        || task.starts_with("locaility-bench")
}

/// Description prefix of the schema_migrations row that marks the one-time
/// retry reset. The baseline usage id follows the prefix.
pub const RETRY_RESET_PREFIX: &str = "retry counter reset; baseline usage id=";
/// schema_migrations version used for the one-time retry reset marker.
pub const RETRY_RESET_MIGRATION: i64 = -1;

/// Highest usage id covered by the one-time retry reset (0 when it never ran).
/// Rounds only count rows after this id, so the reset also rebaselines the
/// counter for tasks that continue afterwards. Stored in schema_migrations so
/// the frozen database schema does not change.
pub fn retry_baseline_usage_id(conn: &Connection) -> i64 {
    conn.query_row(
        "SELECT description FROM schema_migrations WHERE version = ?1",
        params![RETRY_RESET_MIGRATION],
        |row| row.get::<_, String>(0),
    )
    .ok()
    .and_then(|d| {
        d.strip_prefix(RETRY_RESET_PREFIX)
            .and_then(|v| v.trim().parse::<i64>().ok())
    })
    .unwrap_or(0)
}

/// One-time reset of the retry counters on existing usage rows.
///
/// Runs once per database, marked by a schema_migrations row. Before changing
/// anything it writes a consistent backup next to the database (file name
/// plus .pre-retry-reset.bak). Then it sets rounds = 1, is_retry = 0 and
/// clean_first_pass = 1 on rows that were counted as retries, and does the
/// same for effort_events. No usage row is deleted. The baseline id makes
/// later rounds count only rows recorded after the reset. If the backup
/// cannot be written, nothing is changed and the reset is retried on the
/// next start.
pub fn reset_retry_counters_once(conn: &Connection) -> Result<(), String> {
    let done: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM schema_migrations WHERE version = ?1",
            params![RETRY_RESET_MIGRATION],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if done > 0 {
        return Ok(());
    }
    let file: String = conn
        .query_row(
            "SELECT file FROM pragma_database_list WHERE name = 'main'",
            [],
            |r| r.get(0),
        )
        .unwrap_or_default();
    if !file.is_empty() {
        let dest = format!("{file}.pre-retry-reset.bak");
        if !Path::new(&dest).exists() {
            conn.execute("VACUUM INTO ?1", params![dest])
                .map_err(|e| format!("retry reset backup {dest}: {e}"))?;
        }
    }
    let max_id: i64 = conn
        .query_row("SELECT COALESCE(MAX(id), 0) FROM usage", [], |r| r.get(0))
        .map_err(|e| format!("retry reset max id: {e}"))?;
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| format!("retry reset begin: {e}"))?;
    let result = (|| -> rusqlite::Result<()> {
        conn.execute(
            "UPDATE usage SET rounds = 1, is_retry = 0,              clean_first_pass = CASE WHEN clean_first_pass IS NULL THEN NULL ELSE 1 END              WHERE COALESCE(rounds, 1) > 1 OR COALESCE(is_retry, 0) = 1",
            [],
        )?;
        conn.execute(
            "UPDATE effort_events SET rounds = 1, clean_first_pass = 1 WHERE COALESCE(rounds, 1) > 1",
            [],
        )?;
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at, description) VALUES (?1, ?2, ?3)",
            params![
                RETRY_RESET_MIGRATION,
                crate::clock::utc_now_iso(),
                format!("{RETRY_RESET_PREFIX}{max_id}")
            ],
        )?;
        Ok(())
    })();
    match result {
        Ok(()) => conn
            .execute_batch("COMMIT")
            .map_err(|e| format!("retry reset commit: {e}")),
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(format!("retry reset: {e}"))
        }
    }
}

/// Insert or update the `effort_events` row of a task after one of its rounds
/// finished.
pub(super) fn upsert_effort(conn: &Connection, task_id: &str, rounds: i64) {
    let ok_local = super::OK_LOCAL;
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM effort_events WHERE task_id = ?1 ORDER BY id LIMIT 1",
            params![task_id],
            |row| row.get(0),
        )
        .ok();
    let agent: Option<String> = conn
        .query_row(
            &format!(
                "SELECT agent FROM usage WHERE task_id = ?1 AND {ok_local} ORDER BY id DESC LIMIT 1"
            ),
            params![task_id],
            |row| row.get(0),
        )
        .ok();
    let tokens: i64 = conn
        .query_row(
            &format!(
                "SELECT COALESCE(SUM(COALESCE(prompt_tokens, 0) + COALESCE(completion_tokens, 0)), 0) \
                 FROM usage WHERE task_id = ?1 AND {ok_local}"
            ),
            params![task_id],
            |row| row.get(0),
        )
        .unwrap_or(0);
    let wall_ms: i64 = if rounds <= 1 {
        conn.query_row(
            &format!(
                "SELECT COALESCE(latency_ms, 0) FROM usage WHERE task_id = ?1 AND {ok_local} \
                 ORDER BY id DESC LIMIT 1"
            ),
            params![task_id],
            |row| row.get(0),
        )
        .unwrap_or(0)
    } else {
        conn.query_row(
            &format!(
                "SELECT COALESCE((strftime('%s', 'now') - strftime('%s', MIN(ts))) * 1000, 0) \
                 FROM usage WHERE task_id = ?1 AND {ok_local}"
            ),
            params![task_id],
            |row| row.get(0),
        )
        .unwrap_or(0)
    };
    let clean_first_pass = i64::from(rounds == 1);
    let ts = crate::clock::utc_now_iso();
    match existing {
        Some(id) => {
            let _ = conn.execute(
                "UPDATE effort_events SET ts = ?1, agent = ?2, rounds = ?3, clean_first_pass = ?4, \
                 tokens = ?5, wall_ms = ?6 WHERE id = ?7",
                params![ts, agent, rounds, clean_first_pass, tokens, wall_ms, id],
            );
        }
        None => {
            let _ = conn.execute(
                "INSERT INTO effort_events (ts, task_id, agent, rounds, clean_first_pass, tokens, wall_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![ts, task_id, agent, rounds, clean_first_pass, tokens, wall_ms],
            );
        }
    }
}
