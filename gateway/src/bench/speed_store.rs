// gateway/src/bench/speed_store.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The `speed_benchmarks` table in <state-dir>/locaility.db: one row per
//! model, mode, and throughput run (`locaility bench speed`, issue #85).
//! Same database, pragmas, and WAL handshake as the usage log and the
//! challenger benchmarks table. Storage only in Milestone 1; the CLI lands
//! in Milestone 2.

use std::path::Path;

use rusqlite::{params, Connection};
use serde_json::{json, Value};

/// One stored speed run. `details_json` carries per-repetition values and
/// serving settings so the table stays flat while nothing is lost.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone)]
pub struct SpeedBenchRow {
    pub id: Option<i64>,
    pub measured_at: String,
    pub mode: String,
    pub model: String,
    pub hf_repo: Option<String>,
    pub quant: Option<String>,
    pub file_bytes: Option<i64>,
    pub arch: Option<String>,
    pub active_params_b: Option<f64>,
    pub ctx: Option<i64>,
    pub backend: Option<String>,
    pub device: Option<String>,
    pub backend_build: Option<String>,
    pub profile: Option<String>,
    pub gpu_class: Option<String>,
    pub gpu_memory_gib: Option<f64>,
    pub pp_tok_s: Option<f64>,
    pub tg_tok_s: Option<f64>,
    pub tg_stddev: Option<f64>,
    pub ttft_ms: Option<f64>,
    pub repeats: i64,
    pub details: Value,
}

#[cfg_attr(not(test), allow(dead_code))]
impl SpeedBenchRow {
    /// The spec JSON item shape (issue #85): flat measurement fields, a
    /// `hardware` object, `settings` lifted from the details payload, and the
    /// full `details` when present.
    pub fn to_json(&self) -> Value {
        let settings = self
            .details
            .get("settings")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let mut out = json!({
            "measured_at": self.measured_at,
            "mode": self.mode,
            "model": self.model,
            "hf_repo": self.hf_repo,
            "quant": self.quant,
            "file_bytes": self.file_bytes,
            "arch": self.arch,
            "active_params_b": self.active_params_b,
            "ctx": self.ctx,
            "backend": self.backend,
            "device": self.device,
            "backend_build": self.backend_build,
            "profile": self.profile,
            "hardware": {
                "gpu_memory_gib": self.gpu_memory_gib,
                "gpu_class": self.gpu_class,
            },
            "settings": settings,
            "pp_tok_s": self.pp_tok_s,
            "tg_tok_s": self.tg_tok_s,
            "tg_stddev": self.tg_stddev,
            "ttft_ms": self.ttft_ms,
            "repeats": self.repeats,
        });
        if !self.details.is_null() {
            out["details"] = self.details.clone();
        }
        out
    }
}

pub(crate) const SPEED_BENCHMARKS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS speed_benchmarks (
  id INTEGER PRIMARY KEY,
  measured_at TEXT NOT NULL,
  mode TEXT NOT NULL,
  model TEXT NOT NULL,
  hf_repo TEXT,
  quant TEXT,
  file_bytes INTEGER,
  arch TEXT,
  active_params_b REAL,
  ctx INTEGER,
  backend TEXT,
  device TEXT,
  backend_build TEXT,
  profile TEXT,
  gpu_class TEXT,
  gpu_memory_gib REAL,
  pp_tok_s REAL,
  tg_tok_s REAL,
  tg_stddev REAL,
  ttft_ms REAL,
  repeats INTEGER NOT NULL DEFAULT 1,
  details_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS speed_benchmarks_model_mode_ts ON speed_benchmarks (model, mode, measured_at);";

const SCHEMA: &str = SPEED_BENCHMARKS_SCHEMA;

/// Shared column list so every reader maps rows the same way.
const SELECT_COLS: &str = "id, measured_at, mode, model, hf_repo, quant, file_bytes, arch, \
     active_params_b, ctx, backend, device, backend_build, profile, gpu_class, \
     gpu_memory_gib, pp_tok_s, tg_tok_s, tg_stddev, ttft_ms, repeats, details_json";

/// Map one query row into a `SpeedBenchRow`. `details_json` is NOT NULL, so a
/// malformed payload degrades to `Value::Null` instead of failing the query.
fn map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SpeedBenchRow> {
    let details: String = row.get(21)?;
    Ok(SpeedBenchRow {
        id: Some(row.get(0)?),
        measured_at: row.get(1)?,
        mode: row.get(2)?,
        model: row.get(3)?,
        hf_repo: row.get(4)?,
        quant: row.get(5)?,
        file_bytes: row.get(6)?,
        arch: row.get(7)?,
        active_params_b: row.get(8)?,
        ctx: row.get(9)?,
        backend: row.get(10)?,
        device: row.get(11)?,
        backend_build: row.get(12)?,
        profile: row.get(13)?,
        gpu_class: row.get(14)?,
        gpu_memory_gib: row.get(15)?,
        pp_tok_s: row.get(16)?,
        tg_tok_s: row.get(17)?,
        tg_stddev: row.get(18)?,
        ttft_ms: row.get(19)?,
        repeats: row.get(20)?,
        details: serde_json::from_str(&details).unwrap_or(Value::Null),
    })
}

/// Open (or create) <state_dir>/locaility.db, apply pragmas and schema.
#[cfg_attr(not(test), allow(dead_code))]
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
        .map_err(|e| format!("speed_benchmarks schema failed: {}", e))?;
    Ok(conn)
}

/// Insert one speed run row. Returns the new row id.
#[cfg_attr(not(test), allow(dead_code))]
pub fn insert_speed_run(conn: &Connection, row: &SpeedBenchRow) -> Result<i64, String> {
    let details = serde_json::to_string(&row.details)
        .map_err(|e| format!("details are not serializable: {e}"))?;
    conn.execute(
        "INSERT INTO speed_benchmarks
           (measured_at, mode, model, hf_repo, quant, file_bytes, arch,
            active_params_b, ctx, backend, device, backend_build, profile,
            gpu_class, gpu_memory_gib, pp_tok_s, tg_tok_s, tg_stddev,
            ttft_ms, repeats, details_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                 ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)",
        params![
            row.measured_at,
            row.mode,
            row.model,
            row.hf_repo,
            row.quant,
            row.file_bytes,
            row.arch,
            row.active_params_b,
            row.ctx,
            row.backend,
            row.device,
            row.backend_build,
            row.profile,
            row.gpu_class,
            row.gpu_memory_gib,
            row.pp_tok_s,
            row.tg_tok_s,
            row.tg_stddev,
            row.ttft_ms,
            row.repeats,
            details,
        ],
    )
    .map_err(|e| format!("speed benchmark insert failed: {}", e))?;
    Ok(conn.last_insert_rowid())
}

/// Stored speed runs, newest first by id, optionally limited to `limit` rows.
#[cfg_attr(not(test), allow(dead_code))]
pub fn recent_speed_runs(
    conn: &Connection,
    limit: Option<i64>,
) -> Result<Vec<SpeedBenchRow>, String> {
    let sql = match limit {
        Some(n) if n > 0 => {
            format!("SELECT {SELECT_COLS} FROM speed_benchmarks ORDER BY id DESC LIMIT {n}")
        }
        _ => format!("SELECT {SELECT_COLS} FROM speed_benchmarks ORDER BY id DESC"),
    };
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], map_row)
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

/// The latest run (highest id) per (model, mode), optionally filtered to the
/// given models, sorted by model then mode. Used by the finder and dashboard
/// to show each model's most recent measurement.
#[cfg_attr(not(test), allow(dead_code))]
pub fn latest_by_model(
    conn: &Connection,
    models: Option<&[String]>,
) -> Result<Vec<SpeedBenchRow>, String> {
    let mut sql = format!(
        "SELECT {SELECT_COLS} FROM speed_benchmarks \
         WHERE id IN (SELECT MAX(id) FROM speed_benchmarks"
    );
    let mut params: Vec<String> = Vec::new();
    if let Some(list) = models {
        if !list.is_empty() {
            sql.push_str(" WHERE model IN (");
            for (i, m) in list.iter().enumerate() {
                if i > 0 {
                    sql.push_str(", ");
                }
                sql.push_str(&format!("?{}", i + 1));
                params.push(m.clone());
            }
            sql.push(')');
        }
    }
    sql.push_str(" GROUP BY model, mode) ORDER BY model ASC, mode ASC");
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(params.iter()), map_row)
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("locaility-speed-store-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn row(model: &str, mode: &str, measured_at: &str) -> SpeedBenchRow {
        SpeedBenchRow {
            id: None,
            measured_at: measured_at.to_string(),
            mode: mode.to_string(),
            model: model.to_string(),
            hf_repo: Some("org/qwen3-0.6b-gguf".to_string()),
            quant: Some("Q8_0".to_string()),
            file_bytes: Some(640_000_000),
            arch: Some("Qwen3Moe".to_string()),
            active_params_b: Some(0.6),
            ctx: Some(512),
            backend: Some("Vulkan".to_string()),
            device: Some("RDNA3".to_string()),
            backend_build: Some("13146".to_string()),
            profile: Some("llamacpp-single".to_string()),
            gpu_class: Some("dGPU".to_string()),
            gpu_memory_gib: Some(24.0),
            pp_tok_s: Some(1000.0),
            tg_tok_s: Some(100.0),
            tg_stddev: Some(2.5),
            ttft_ms: Some(12.0),
            repeats: 5,
            details: json!({
                "settings": {"ctx": 512, "flash_attn": true},
                "reps": [{"pp": 1000.0, "tg": 100.0}],
            }),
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
            .query_row("SELECT COUNT(*) FROM speed_benchmarks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn insert_and_read_back_roundtrip() {
        let dir = tmp_dir("roundtrip");
        let conn = open(&dir).expect("open");
        let id = insert_speed_run(&conn, &row("qwen3-0.6b", "raw", "2026-12-26T00:00:00Z"))
            .expect("insert");
        assert!(id > 0);
        let runs = recent_speed_runs(&conn, None).expect("recent");
        assert_eq!(runs.len(), 1);
        let r = &runs[0];
        assert_eq!(r.id, Some(id));
        assert_eq!(r.model, "qwen3-0.6b");
        assert_eq!(r.mode, "raw");
        assert_eq!(r.quant.as_deref(), Some("Q8_0"));
        assert_eq!(r.tg_tok_s, Some(100.0));
        assert_eq!(r.repeats, 5);
        assert_eq!(r.details["settings"]["flash_attn"], json!(true));
        // The JSON item shape nests hardware and lifts settings out of details.
        let v = r.to_json();
        assert_eq!(v["hardware"]["gpu_memory_gib"], json!(24.0));
        assert_eq!(v["hardware"]["gpu_class"], json!("dGPU"));
        assert_eq!(v["settings"], json!({"ctx": 512, "flash_attn": true}));
        assert_eq!(v["details"]["reps"][0]["tg"], json!(100.0));
        assert!(v.get("id").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn to_json_omits_details_when_null_and_uses_empty_settings() {
        let mut r = row("qwen3-0.6b", "served", "2026-12-26T00:00:00Z");
        r.details = Value::Null;
        let v = r.to_json();
        assert!(v.get("details").is_none());
        assert_eq!(v["settings"], json!({}));
    }

    #[test]
    fn latest_by_model_dedupes_and_filters() {
        let dir = tmp_dir("latest");
        let conn = open(&dir).expect("open");
        // Two modes for one model, plus a second model, with older rows first.
        insert_speed_run(&conn, &row("qwen3-0.6b", "raw", "2026-12-20T00:00:00Z")).unwrap();
        insert_speed_run(&conn, &row("qwen3-0.6b", "raw", "2026-12-26T00:00:00Z")).unwrap();
        insert_speed_run(&conn, &row("qwen3-0.6b", "served", "2026-12-26T00:00:00Z")).unwrap();
        insert_speed_run(&conn, &row("qwen4", "raw", "2026-12-26T00:00:00Z")).unwrap();
        let latest = latest_by_model(&conn, None).expect("latest");
        assert_eq!(latest.len(), 3);
        // Sorted by model ASC, then mode ASC; newest row wins per (model, mode).
        assert_eq!(latest[0].model, "qwen3-0.6b");
        assert_eq!(latest[0].mode, "raw");
        assert_eq!(latest[0].measured_at, "2026-12-26T00:00:00Z");
        assert_eq!(latest[1].mode, "served");
        assert_eq!(latest[2].model, "qwen4");
        // Filtering keeps only the requested models.
        let filtered = latest_by_model(&conn, Some(&["qwen4".to_string()])).expect("filtered");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].model, "qwen4");
        let none = latest_by_model(&conn, Some(&[])).expect("empty filter");
        assert_eq!(none.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn forward_migration_adds_speed_table_and_preserves_existing_rows() {
        let dir = tmp_dir("migration");
        let path = dir.join("locaility.db");
        // Simulate an existing v3 database: schema_version 3, a usage row,
        // and a benchmarks row, but no speed_benchmarks table.
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (version INTEGER NOT NULL);
             INSERT INTO schema_version (version) VALUES (3);
             CREATE TABLE usage (
                 id INTEGER PRIMARY KEY,
                 ts TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 agent TEXT NOT NULL DEFAULT 'unknown',
                 model TEXT,
                 prompt_tokens INTEGER,
                 completion_tokens INTEGER
             );
             INSERT INTO usage (ts, kind, model, prompt_tokens, completion_tokens)
             VALUES ('2026-12-01T00:00:00Z', 'local', 'qwen3-0.6b', 100, 50);",
        )
        .unwrap();
        conn.execute_batch(crate::bench::store::BENCHMARKS_SCHEMA)
            .unwrap();
        crate::bench::store::insert_run(
            &conn,
            &crate::bench::store::BenchRow {
                ts: "2026-12-01T00:00:00Z".to_string(),
                role: "code".to_string(),
                incumbent: "qwen3-0.6b".to_string(),
                challenger: "qwen4".to_string(),
                incumbent_pass_rate: 0.5,
                challenger_pass_rate: 1.0,
                incumbent_tok_s: 40.0,
                challenger_tok_s: 55.0,
                incumbent_ttft_ms: 120.0,
                challenger_ttft_ms: 90.0,
                winner: "challenger".to_string(),
                promoted: false,
                details: json!({}),
            },
        )
        .unwrap();

        // The forward-only migration must add speed_benchmarks without
        // touching the existing usage and benchmarks rows.
        crate::schema::migrate_usage_db(&conn).expect("migrate");
        let speed_table: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'speed_benchmarks'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(speed_table, 1);
        let usage: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM usage WHERE model = 'qwen3-0.6b'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(usage, 1);
        let benchmarks: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM benchmarks WHERE role = 'code'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(benchmarks, 1);
        // The new table is writable through the store helpers.
        let id = insert_speed_run(&conn, &row("qwen3-0.6b", "raw", "2026-12-26T00:00:00Z"))
            .expect("insert after migration");
        assert!(id > 0);
        drop(conn);

        // A second open sees the migrated schema and the stored row.
        let conn2 = open(&dir).expect("reopen");
        let runs = recent_speed_runs(&conn2, None).expect("recent");
        assert_eq!(runs.len(), 1);
        assert!(dir.join("locaility.db").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
