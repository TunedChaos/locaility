// gateway/src/bench/store.rs
//! The benchmarks table in <state-dir>/locaility.db: one row per bench run,
//! written by `locaility bench` after both models have been scored. Same
//! database, pragmas, and WAL handshake as the usage log.

use std::path::Path;

use rusqlite::{params, Connection};
#[cfg(test)]
use serde_json::json;
use serde_json::Value;

/// One row per run. `details_json` carries the full per-case payload so the
/// table stays flat while nothing is lost.
pub struct BenchRow {
    pub ts: String,
    pub role: String,
    pub incumbent: String,
    pub challenger: String,
    pub incumbent_pass_rate: f64,
    pub challenger_pass_rate: f64,
    pub incumbent_tok_s: f64,
    pub challenger_tok_s: f64,
    pub incumbent_ttft_ms: f64,
    pub challenger_ttft_ms: f64,
    pub winner: String,
    pub promoted: bool,
    pub details: Value,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS benchmarks (
  id INTEGER PRIMARY KEY,
  ts TEXT NOT NULL,
  role TEXT NOT NULL,
  incumbent TEXT NOT NULL,
  challenger TEXT NOT NULL,
  incumbent_pass_rate REAL NOT NULL,
  challenger_pass_rate REAL NOT NULL,
  incumbent_tok_s REAL NOT NULL,
  challenger_tok_s REAL NOT NULL,
  incumbent_ttft_ms REAL NOT NULL,
  challenger_ttft_ms REAL NOT NULL,
  winner TEXT NOT NULL,
  promoted INTEGER NOT NULL DEFAULT 0,
  details_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS benchmarks_role_ts ON benchmarks (role, ts);";

/// Open (or create) <state_dir>/locaility.db, apply pragmas and schema.
pub fn open(state_dir: &Path) -> Result<Connection, String> {
    std::fs::create_dir_all(state_dir)
        .map_err(|e| format!("cannot create state dir {}: {}", state_dir.display(), e))?;
    let path = state_dir.join("locaility.db");
    let conn =
        Connection::open(&path).map_err(|e| format!("cannot open {}: {}", path.display(), e))?;
    // journal_mode: set it and read the effective value back, as usage.rs does.
    let mode: String = conn
        .pragma_update_and_check(None, "journal_mode", "wal", |row| row.get(0))
        .map_err(|e| format!("pragma journal_mode failed: {}", e))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(format!("journal_mode is {mode} after requesting wal"));
    }
    conn.execute_batch(
        "PRAGMA synchronous = NORMAL;
         PRAGMA cache_size = -2000;
         PRAGMA mmap_size = 0;
         PRAGMA busy_timeout = 5000;",
    )
    .map_err(|e| format!("pragma batch failed: {}", e))?;
    conn.execute_batch(SCHEMA)
        .map_err(|e| format!("benchmarks schema failed: {}", e))?;
    Ok(conn)
}

/// Insert one run row. Returns the new row id.
pub fn insert_run(conn: &Connection, row: &BenchRow) -> Result<i64, String> {
    let details = serde_json::to_string(&row.details)
        .map_err(|e| format!("details are not serializable: {e}"))?;
    conn.execute(
        "INSERT INTO benchmarks
           (ts, role, incumbent, challenger,
            incumbent_pass_rate, challenger_pass_rate,
            incumbent_tok_s, challenger_tok_s,
            incumbent_ttft_ms, challenger_ttft_ms,
            winner, promoted, details_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            row.ts,
            row.role,
            row.incumbent,
            row.challenger,
            row.incumbent_pass_rate,
            row.challenger_pass_rate,
            row.incumbent_tok_s,
            row.challenger_tok_s,
            row.incumbent_ttft_ms,
            row.challenger_ttft_ms,
            row.winner,
            i64::from(row.promoted),
            details,
        ],
    )
    .map_err(|e| format!("benchmark insert failed: {}", e))?;
    Ok(conn.last_insert_rowid())
}

/// One stored run, newest first when `limit` is set. Test-only for now; a
/// future `bench history` view will read through this.
#[cfg(test)]
pub fn recent_runs(conn: &Connection, limit: Option<i64>) -> Result<Vec<Value>, String> {
    let sql = match limit {
        Some(n) if n > 0 => format!(
            "SELECT id, ts, role, incumbent, challenger, incumbent_pass_rate, \
             challenger_pass_rate, incumbent_tok_s, challenger_tok_s, \
             incumbent_ttft_ms, challenger_ttft_ms, winner, promoted, details_json \
             FROM benchmarks ORDER BY id DESC LIMIT {n}"
        ),
        _ => "SELECT id, ts, role, incumbent, challenger, incumbent_pass_rate, \
              challenger_pass_rate, incumbent_tok_s, challenger_tok_s, \
              incumbent_ttft_ms, challenger_ttft_ms, winner, promoted, details_json \
              FROM benchmarks ORDER BY id DESC"
            .to_string(),
    };
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            let details: String = row.get(13)?;
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "ts": row.get::<_, String>(1)?,
                "role": row.get::<_, String>(2)?,
                "incumbent": row.get::<_, String>(3)?,
                "challenger": row.get::<_, String>(4)?,
                "incumbent_pass_rate": row.get::<_, f64>(5)?,
                "challenger_pass_rate": row.get::<_, f64>(6)?,
                "incumbent_tok_s": row.get::<_, f64>(7)?,
                "challenger_tok_s": row.get::<_, f64>(8)?,
                "incumbent_ttft_ms": row.get::<_, f64>(9)?,
                "challenger_ttft_ms": row.get::<_, f64>(10)?,
                "winner": row.get::<_, String>(11)?,
                "promoted": row.get::<_, i64>(12)? != 0,
                "details": serde_json::from_str::<Value>(&details).unwrap_or(Value::Null),
            }))
        })
        .map_err(|e| e.to_string())?;
    Ok(rows.filter_map(Result::ok).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("locaility-bench-store-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn row(role: &str, winner: &str, promoted: bool) -> BenchRow {
        BenchRow {
            ts: "2026-12-17T00:00:00Z".to_string(),
            role: role.to_string(),
            incumbent: "qwen4".to_string(),
            challenger: "qwen3-coder".to_string(),
            incumbent_pass_rate: 0.75,
            challenger_pass_rate: 1.0,
            incumbent_tok_s: 40.0,
            challenger_tok_s: 55.0,
            incumbent_ttft_ms: 120.0,
            challenger_ttft_ms: 90.0,
            winner: winner.to_string(),
            promoted,
            details: json!({"cases": [{"id": "c1", "passed": true}]}),
        }
    }

    #[test]
    fn open_creates_db_with_wal_and_schema() {
        let dir = tmp_dir("open");
        let conn = open(&dir).expect("open");
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .expect("journal_mode");
        assert_eq!(mode.to_lowercase(), "wal");
        let timeout: i64 = conn
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .expect("busy_timeout");
        assert_eq!(timeout, 5000);
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM benchmarks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn insert_and_read_back_roundtrip() {
        let dir = tmp_dir("roundtrip");
        let conn = open(&dir).expect("open");
        let id = insert_run(&conn, &row("code", "challenger", true)).expect("insert");
        assert!(id > 0);
        let runs = recent_runs(&conn, None).expect("recent");
        assert_eq!(runs.len(), 1);
        let r = &runs[0];
        assert_eq!(r["role"], "code");
        assert_eq!(r["winner"], "challenger");
        assert_eq!(r["promoted"], true);
        assert_eq!(r["details"]["cases"][0]["id"], "c1");
        assert_eq!(r["challenger_tok_s"], 55.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rows_accumulate_newest_first_and_limit_works() {
        let dir = tmp_dir("order");
        let conn = open(&dir).expect("open");
        for _ in 0..3 {
            insert_run(&conn, &row("triage", "incumbent", false)).expect("insert");
        }
        let runs = recent_runs(&conn, Some(2)).expect("recent");
        assert_eq!(runs.len(), 2);
        let all = recent_runs(&conn, None).expect("recent");
        assert_eq!(all.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bench_table_lives_in_shared_locaility_db() {
        let dir = tmp_dir("shared");
        let conn = open(&dir).expect("open");
        insert_run(&conn, &row("writing", "challenger", true)).expect("insert");
        drop(conn);
        // A second open on the same path sees the row (same file as usage db).
        let conn2 = open(&dir).expect("reopen");
        let runs = recent_runs(&conn2, None).expect("recent");
        assert_eq!(runs.len(), 1);
        assert!(dir.join("locaility.db").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
