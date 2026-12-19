// gateway/src/usage.rs
//! Finished request and skip records in SQLite (spec 6 and 7). Same schema,
//! pragmas, and report shape as src/locaility/usage_db.py. The active queue is
//! never stored. An older usage.jsonl in the state directory is imported once,
//! then renamed to usage.jsonl.imported.
//!
//! The Connection lives behind a std::sync::Mutex and every query runs on
//! tokio::task::spawn_blocking so a slow disk never blocks the runtime.

use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection};
use serde_json::{json, Value};

use crate::clock;

/// journal_mode is set with pragma_update_and_check so the effective value is
/// read back and verified, exactly as the task requires.
const SCHEMA_BASE: &str = "
CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS usage (
  id INTEGER PRIMARY KEY,
  ts TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('local', 'skip')),
  agent TEXT NOT NULL DEFAULT 'unknown',
  tag TEXT, model TEXT, slot TEXT, endpoint TEXT,
  status INTEGER, outcome TEXT,
  prompt_tokens INTEGER, completion_tokens INTEGER,
  queue_ms INTEGER, latency_ms INTEGER,
  stream INTEGER NOT NULL DEFAULT 0,
  reason TEXT,
  ttft_ms INTEGER, rounds INTEGER, task_id TEXT, clean_first_pass INTEGER,
  cached_prompt_tokens INTEGER
);
CREATE INDEX IF NOT EXISTS usage_ts ON usage (ts);
CREATE INDEX IF NOT EXISTS usage_model ON usage (model, ts);
CREATE INDEX IF NOT EXISTS usage_agent ON usage (agent, ts);
";

/// Cloud-side usage metering per task (issue #18). CREATE TABLE IF NOT EXISTS
/// runs on every open, so existing databases pick the table up as an additive
/// migration with no version bump, like TASK_TABLE_DDL.
pub(crate) const CLOUD_USAGE_DDL: &str = "
CREATE TABLE IF NOT EXISTS cloud_usage (
  id INTEGER PRIMARY KEY,
  ts TEXT NOT NULL,
  agent TEXT NOT NULL DEFAULT 'unknown',
  task_id TEXT NOT NULL,
  model TEXT,
  tag TEXT,
  tokens_in INTEGER NOT NULL DEFAULT 0,
  tokens_out INTEGER NOT NULL DEFAULT 0,
  cached_tokens INTEGER NOT NULL DEFAULT 0,
  reason TEXT
);
CREATE INDEX IF NOT EXISTS cloud_usage_ts ON cloud_usage (ts);
CREATE INDEX IF NOT EXISTS cloud_usage_task ON cloud_usage (task_id);
CREATE INDEX IF NOT EXISTS cloud_usage_agent ON cloud_usage (agent);
";

/// Persistent task holds and the FIFO task queue (issue #16). CREATE TABLE IF
/// NOT EXISTS runs on every open, so existing databases pick the tables up as
/// an additive migration with no version bump. The DDL lives here (the schema
/// owner) and task_holds.rs reuses it for its own connection and tests.
pub(crate) const TASK_TABLE_DDL: &str = "
CREATE TABLE IF NOT EXISTS task_holds (
  task_id TEXT NOT NULL,
  slot_name TEXT NOT NULL,
  model TEXT,
  owner_pid INTEGER,
  owner_host TEXT NOT NULL DEFAULT '',
  steps_declared INTEGER,
  steps_done INTEGER NOT NULL DEFAULT 0,
  rounds INTEGER NOT NULL DEFAULT 0,
  created_at REAL NOT NULL,
  last_seen REAL NOT NULL,
  PRIMARY KEY (task_id, slot_name)
);
CREATE INDEX IF NOT EXISTS task_holds_last_seen ON task_holds (last_seen);
CREATE TABLE IF NOT EXISTS task_queue (
  task_id TEXT NOT NULL PRIMARY KEY,
  model TEXT NOT NULL,
  queued_at REAL NOT NULL,
  last_seen REAL NOT NULL
);
";

/// The full schema applied on every open: usage tables, cloud usage, and task
/// holds. concat! cannot take const identifiers, so the DDL constants are
/// joined at runtime instead.
pub(crate) fn schema() -> String {
    format!("{SCHEMA_BASE}{CLOUD_USAGE_DDL}{TASK_TABLE_DDL}")
}

const COLUMNS: &str = "ts, kind, agent, tag, model, slot, endpoint, status, outcome, prompt_tokens, completion_tokens, queue_ms, latency_ms, stream, reason, ttft_ms, rounds, task_id, clean_first_pass, cached_prompt_tokens";

const CLOUD_COLUMNS: &str =
    "ts, agent, task_id, model, tag, tokens_in, tokens_out, cached_tokens, reason";

/// group_by name -> SQL key expression (mirrors usage_db.GROUPS).
fn group_expr(group_by: &str) -> &'static str {
    match group_by {
        "agent" => "agent",
        "tag" => "COALESCE(tag, '(none)')",
        "day" => "substr(ts, 1, 10)",
        _ => "model",
    }
}

/// One finished request or skip record. Missing fields are stored as SQL NULL,
/// except agent (empty becomes "unknown") and stream (stored as 0/1).
#[derive(Debug, Clone)]
pub struct UsageRecord {
    pub ts: Option<String>,
    pub kind: String,
    pub agent: Option<String>,
    pub tag: Option<String>,
    pub model: Option<String>,
    pub slot: Option<String>,
    pub endpoint: Option<String>,
    pub status: Option<i64>,
    pub outcome: Option<String>,
    pub prompt_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    pub queue_ms: Option<i64>,
    pub latency_ms: Option<i64>,
    pub stream: bool,
    pub reason: Option<String>,
    pub ttft_ms: Option<i64>,
    pub rounds: Option<i64>,
    pub task_id: Option<String>,
    pub clean_first_pass: Option<i64>,
    /// Prompt tokens served from the backend's prompt cache (issue #18):
    /// OpenAI `prompt_tokens_details.cached_tokens`, `cached_tokens`, or
    /// llama.cpp `timings.cache_n`. NULL when the backend does not report it.
    pub cached_prompt_tokens: Option<i64>,
}

impl Default for UsageRecord {
    fn default() -> Self {
        Self {
            ts: None,
            kind: "local".to_string(),
            agent: None,
            tag: None,
            model: None,
            slot: None,
            endpoint: None,
            status: None,
            outcome: None,
            prompt_tokens: None,
            completion_tokens: None,
            queue_ms: None,
            latency_ms: None,
            stream: false,
            reason: None,
            ttft_ms: None,
            rounds: None,
            task_id: None,
            clean_first_pass: None,
            cached_prompt_tokens: None,
        }
    }
}

/// One row of recorded cloud-side usage per task (issue #18): tokens an agent
/// spent on a cloud model instead of the local one. Written by the
/// POST /admin/usage/cloud endpoint and `llm-ask cloud`.
#[derive(Debug, Clone, Default)]
pub struct CloudUsageRecord {
    pub ts: Option<String>,
    pub agent: Option<String>,
    pub task_id: Option<String>,
    pub model: Option<String>,
    pub tag: Option<String>,
    pub tokens_in: i64,
    pub tokens_out: i64,
    pub cached_tokens: i64,
    pub reason: Option<String>,
}

/// SQLite-backed usage log. Cheap to clone (an Arc inside).
#[derive(Clone)]
pub struct UsageDb {
    pub(crate) conn: Arc<Mutex<Connection>>,
}

impl UsageDb {
    /// Open (or create) <state_dir>/locaility.db, apply pragmas and schema, and
    /// import a legacy usage.jsonl once.
    pub fn new(state_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(state_dir)
            .map_err(|e| format!("cannot create state dir {}: {}", state_dir.display(), e))?;
        let path = state_dir.join("locaility.db");
        let conn = Connection::open(&path)
            .map_err(|e| format!("cannot open {}: {}", path.display(), e))?;
        {
            // journal_mode: set it and read the effective value back.
            let mode: String = conn
                .pragma_update_and_check(None, "journal_mode", "wal", |row| row.get(0))
                .map_err(|e| format!("pragma journal_mode failed: {}", e))?;
            if !mode.eq_ignore_ascii_case("wal") {
                return Err(format!("journal_mode is {} after requesting wal", mode));
            }
            conn.execute_batch(
                "PRAGMA synchronous = NORMAL;
                 PRAGMA cache_size = -2000;
                 PRAGMA mmap_size = 0;
                 PRAGMA foreign_keys = ON;
                 PRAGMA busy_timeout = 5000;",
            )
            .map_err(|e| format!("pragma batch failed: {}", e))?;
            conn.execute_batch(&schema())
                .map_err(|e| format!("schema failed: {}", e))?;
            let version: i64 = conn
                .query_row("SELECT COUNT(*) FROM schema_version", [], |row| row.get(0))
                .map_err(|e| e.to_string())?;
            if version == 0 {
                conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
                    .map_err(|e| e.to_string())?;
            }
            // Additive dashboard migration (effort_events, resource_samples,
            // and the ttft/rounds/task columns on older databases). Non-fatal:
            // a failure only degrades the history graphs.
            if let Err(e) = crate::history::migrate(&conn) {
                eprintln!("locaility: history migration: {e}");
            }
            // Additive usage-monitor migration (monitor_samples, monitor_events).
            // Non-fatal: a failure only degrades the monitor card.
            if let Err(e) = crate::monitor::migrate(&conn) {
                eprintln!("locaility: monitor migration: {e}");
            }
            // Additive energy migration (energy_samples). Non-fatal: a
            // failure only degrades the energy card.
            if let Err(e) = crate::energy::migrate(&conn) {
                eprintln!("locaility: energy migration: {e}");
            }
        }
        import_jsonl(&conn, state_dir);
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Insert one record on a blocking thread. Returns false on failure
    /// (never panics), matching the reference which swallows storage errors.
    pub async fn append(&self, record: UsageRecord) -> bool {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
            insert_record(&conn, &record)
        })
        .await
        .unwrap_or(false)
    }

    /// Synchronous insert for paths that cannot await (a streaming response
    /// body that is dropped mid-flight). Errors are swallowed, like `append`.
    pub fn append_sync(&self, record: &UsageRecord) -> bool {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        insert_record(&conn, record)
    }

    /// Insert a finished request record through the full recording path:
    /// successful local generations also get task rounds, ttft fallback and an
    /// effort_events row (see `record_successful_local`). Skips, failures and
    /// embeddings insert plainly, like `append`.
    pub async fn append_record(&self, record: UsageRecord) -> bool {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
            let mut record = record;
            record_successful_local(&conn, &mut record)
        })
        .await
        .unwrap_or(false)
    }

    /// Synchronous `append_record` for paths that cannot await.
    pub fn append_record_sync(&self, record: &mut UsageRecord) -> bool {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        record_successful_local(&conn, record)
    }

    /// Insert one recorded cloud-usage row (issue #18). Returns false on
    /// failure, never panics, like `append`.
    pub async fn append_cloud(&self, record: CloudUsageRecord) -> bool {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
            insert_cloud_record(&conn, &record)
        })
        .await
        .unwrap_or(false)
    }

    /// Synchronous `append_cloud` for the CLI, which cannot await.
    pub fn append_cloud_sync(&self, record: &CloudUsageRecord) -> bool {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        insert_cloud_record(&conn, record)
    }

    /// The GET /admin/usage report in the usage_db.report shape. since_epoch is
    /// epoch seconds (UTC) or None; group_by is one of model, agent, tag, day.
    /// ROI rates come from the gateway config defaults.
    pub async fn report(&self, since_epoch: Option<f64>, group_by: &str) -> Value {
        let gw = crate::config::GatewayConfig::default();
        self.report_with_rates(
            since_epoch,
            group_by,
            gw.cloud_input_usd_per_1m,
            gw.cloud_output_usd_per_1m,
        )
        .await
    }

    /// Same as `report` but with explicit cloud rates (USD per 1M tokens),
    /// used by GET /admin/usage so the config can override the defaults.
    pub async fn report_with_rates(
        &self,
        since_epoch: Option<f64>,
        group_by: &str,
        in_rate: f64,
        out_rate: f64,
    ) -> Value {
        let conn = self.conn.clone();
        let key = group_expr(group_by).to_string();
        let since = since_epoch.map(|epoch| clock::epoch_to_utc_iso(epoch as i64));
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
            build_report(&conn, &key, since.as_deref(), in_rate, out_rate)
        })
        .await
        .unwrap_or_else(|_| empty_report(0, 0))
    }

    /// Read usage rows since `since_epoch` (UTC) for `llm-ask usage`.
    pub fn raw_rows_since(&self, since_epoch: Option<i64>) -> Vec<UsageRecord> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let since = since_epoch.map(clock::epoch_to_utc_iso);
        let (sql, args): (String, Vec<String>) = match &since {
            Some(s) => (
                format!("SELECT {COLUMNS} FROM usage WHERE ts >= ? ORDER BY ts"),
                vec![s.clone()],
            ),
            None => (format!("SELECT {COLUMNS} FROM usage ORDER BY ts"), vec![]),
        };
        let Ok(mut stmt) = conn.prepare(&sql) else {
            return Vec::new();
        };
        stmt.query_map(rusqlite::params_from_iter(args.iter()), |row| {
            let stream_i: i64 = row.get(13)?;
            Ok(UsageRecord {
                ts: row.get(0)?,
                kind: row.get(1)?,
                agent: row.get(2)?,
                tag: row.get(3)?,
                model: row.get(4)?,
                slot: row.get(5)?,
                endpoint: row.get(6)?,
                status: row.get(7)?,
                outcome: row.get(8)?,
                prompt_tokens: row.get(9)?,
                completion_tokens: row.get(10)?,
                queue_ms: row.get(11)?,
                latency_ms: row.get(12)?,
                stream: stream_i != 0,
                reason: row.get(14)?,
                ttft_ms: row.get(15)?,
                rounds: row.get(16)?,
                task_id: row.get(17)?,
                clean_first_pass: row.get(18)?,
                cached_prompt_tokens: row.get(19)?,
            })
        })
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }
}

fn insert_record(conn: &Connection, record: &UsageRecord) -> bool {
    let ts = record.ts.clone().unwrap_or_else(clock::utc_now_iso);
    let kind = if record.kind == "skip" {
        "skip"
    } else {
        "local"
    };
    let agent = match record.agent.as_deref() {
        Some(a) if !a.is_empty() => a.to_string(),
        _ => "unknown".to_string(),
    };
    let placeholders = vec!["?"; 20].join(", ");
    let sql = format!("INSERT INTO usage ({}) VALUES ({})", COLUMNS, placeholders);
    conn.execute(
        &sql,
        params![
            ts,
            kind,
            agent,
            record.tag.as_deref(),
            record.model.as_deref(),
            record.slot.as_deref(),
            record.endpoint.as_deref(),
            record.status,
            record.outcome.as_deref(),
            record.prompt_tokens,
            record.completion_tokens,
            record.queue_ms,
            record.latency_ms,
            record.stream as i64,
            record.reason.as_deref(),
            record.ttft_ms,
            record.rounds,
            record.task_id.as_deref(),
            record.clean_first_pass,
            record.cached_prompt_tokens,
        ],
    )
    .is_ok()
}

/// Insert one cloud-usage row. Errors are swallowed, like `insert_record`.
fn insert_cloud_record(conn: &Connection, record: &CloudUsageRecord) -> bool {
    let ts = record.ts.clone().unwrap_or_else(clock::utc_now_iso);
    let agent = match record.agent.as_deref() {
        Some(a) if !a.is_empty() => a.to_string(),
        _ => "unknown".to_string(),
    };
    let placeholders = ["?"; 9].join(", ");
    let sql = format!(
        "INSERT INTO cloud_usage ({}) VALUES ({})",
        CLOUD_COLUMNS, placeholders
    );
    conn.execute(
        &sql,
        params![
            ts,
            agent,
            record.task_id.as_deref(),
            record.model.as_deref(),
            record.tag.as_deref(),
            record.tokens_in,
            record.tokens_out,
            record.cached_tokens,
            record.reason.as_deref(),
        ],
    )
    .is_ok()
}

/// A successful local generation row: not a skip, and not a failed outcome.
/// The same definition the reports and the rounds counter use.
const OK_LOCAL: &str = "kind = 'local' AND (outcome IS NULL OR outcome = 'ok')";

/// The number of earlier successful local rows with the same task_id. The
/// caller adds 1 for the row that is about to be inserted.
fn count_task_rounds(conn: &Connection, task_id: &str) -> i64 {
    conn.query_row(
        &format!(
            "SELECT COUNT(*) FROM usage WHERE task_id = ?1 AND {}",
            OK_LOCAL
        ),
        params![task_id],
        |row| row.get::<_, i64>(0),
    )
    .unwrap_or(0)
}

/// Record a finished successful local generation: fill task_id (a generated
/// per-request id when the client sent no X-LOCAILITY-Task), rounds and
/// clean_first_pass, insert the usage row, then upsert the task's effort row
/// so the dashboard effort graph has real data. Skips, failed outcomes and
/// embedding requests take the plain path (no rounds, no effort row). Returns
/// false only when the insert fails.
pub(crate) fn record_successful_local(conn: &Connection, record: &mut UsageRecord) -> bool {
    if record.kind == "skip" {
        return insert_record(conn, record);
    }
    let failed = record.outcome.as_deref().is_some_and(|o| o != "ok");
    if failed {
        return insert_record(conn, record);
    }
    if record.endpoint.as_deref() == Some("/v1/embeddings") {
        return insert_record(conn, record);
    }
    if record.ttft_ms.is_none() {
        record.ttft_ms = record.latency_ms;
    }
    if record.task_id.is_none() {
        record.task_id = Some(crate::clock::new_request_task_id());
    }
    let task_id = record.task_id.clone().unwrap_or_default();
    let rounds = count_task_rounds(conn, &task_id) + 1;
    record.rounds = Some(rounds);
    record.clean_first_pass = Some(i64::from(rounds == 1));
    if !insert_record(conn, record) {
        return false;
    }
    upsert_effort(conn, &task_id, rounds);
    true
}

/// Insert or update the effort_events row of a task after one of its rounds
/// finished. Rounds is the request count in the task, tokens the task's
/// prompt+completion total, wall_ms the single request's latency on the first
/// round and first-to-last request time afterwards, agent the task's agent.
fn upsert_effort(conn: &Connection, task_id: &str, rounds: i64) {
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
                "SELECT agent FROM usage WHERE task_id = ?1 AND {} ORDER BY id DESC LIMIT 1",
                OK_LOCAL
            ),
            params![task_id],
            |row| row.get(0),
        )
        .ok();
    let tokens: i64 = conn
        .query_row(
            &format!(
                "SELECT COALESCE(SUM(COALESCE(prompt_tokens, 0) + COALESCE(completion_tokens, 0)), 0) \
                 FROM usage WHERE task_id = ?1 AND {}",
                OK_LOCAL
            ),
            params![task_id],
            |row| row.get(0),
        )
        .unwrap_or(0);
    let wall_ms: i64 = if rounds <= 1 {
        conn.query_row(
            &format!(
                "SELECT COALESCE(latency_ms, 0) FROM usage WHERE task_id = ?1 AND {} \
                 ORDER BY id DESC LIMIT 1",
                OK_LOCAL
            ),
            params![task_id],
            |row| row.get(0),
        )
        .unwrap_or(0)
    } else {
        // First round's start to now, in milliseconds.
        conn.query_row(
            &format!(
                "SELECT COALESCE((strftime('%s', 'now') - strftime('%s', MIN(ts))) * 1000, 0) \
                 FROM usage WHERE task_id = ?1 AND {}",
                OK_LOCAL
            ),
            params![task_id],
            |row| row.get(0),
        )
        .unwrap_or(0)
    };
    let clean_first_pass = i64::from(rounds == 1);
    let ts = clock::utc_now_iso();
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

/// Token/latency totals over ok local rows, feeding the ROI estimates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoiTotals {
    pub ok: i64,
    pub prompt: i64,
    pub completion: i64,
    pub latency_ms: i64,
    pub warm: i64,
    /// Prompt tokens served from the backend prompt cache (issue #18).
    pub cached: i64,
    /// Recorded cloud-side usage rows (issue #18), for the dashboard's
    /// "cloud tokens alongside local tokens" figures.
    pub cloud_requests: i64,
    pub cloud_tokens_in: i64,
    pub cloud_tokens_out: i64,
    pub cloud_cached: i64,
}

/// Price one span of local work at cloud rates (the shared savings calc,
/// issue #18): new prompt tokens at the full input rate, cached prompt tokens
/// at 10% of it (the cache-hit discount), completion tokens at the output
/// rate. Returns USD.
pub fn price_local_savings(
    new_prompt: i64,
    cached: i64,
    completion: i64,
    in_rate: f64,
    out_rate: f64,
) -> f64 {
    (new_prompt as f64 / 1_000_000.0) * in_rate
        + (cached as f64 / 1_000_000.0) * in_rate * 0.1
        + (completion as f64 / 1_000_000.0) * out_rate
}

/// Additive ROI fields shared by GET /admin/usage and `llm-ask usage`.
/// Rates are USD per 1M tokens. avg_tok_s is 0 without latency data;
/// warm_hit_pct counts ok local rows whose queue_ms is under 500 (or NULL).
/// est_cloud_saved_usd prices cached prompt tokens at 10% of the input rate
/// and is always an estimate (is_estimate: true).
pub fn roi_fields(t: &RoiTotals, in_rate: f64, out_rate: f64) -> Value {
    let avg_tok_s = if t.latency_ms > 0 {
        t.completion as f64 / (t.latency_ms as f64 / 1000.0)
    } else {
        0.0
    };
    let warm_hit_pct = if t.ok > 0 {
        100.0 * t.warm as f64 / t.ok as f64
    } else {
        0.0
    };
    let cached = t.cached.min(t.prompt.max(0));
    let new_prompt = (t.prompt - cached).max(0);
    let saved = price_local_savings(new_prompt, cached, t.completion, in_rate, out_rate);
    json!({
        "prompt_tokens": t.prompt,
        "completion_tokens": t.completion,
        "new_prompt_tokens": new_prompt,
        "cached_prompt_tokens": cached,
        "avg_tok_s": round2(avg_tok_s),
        "warm_hit_pct": round1(warm_hit_pct),
        "est_cloud_saved_usd": round4(saved),
        "is_estimate": true,
        "cloud_requests": t.cloud_requests,
        "cloud_tokens_in": t.cloud_tokens_in,
        "cloud_tokens_out": t.cloud_tokens_out,
        "cloud_cached_tokens": t.cloud_cached,
    })
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub(crate) fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn build_report(
    conn: &Connection,
    key: &str,
    since: Option<&str>,
    in_rate: f64,
    out_rate: f64,
) -> Value {
    let (where_sql, args): (&str, Vec<String>) = match since {
        Some(s) => (" AND ts >= ?", vec![s.to_string()]),
        None => ("", vec![]),
    };
    let local_sql = format!(
        "SELECT COUNT(*) FROM usage WHERE kind = 'local' AND (outcome IS NULL OR outcome = 'ok'){}",
        where_sql
    );
    let skipped_sql = format!(
        "SELECT COUNT(*) FROM usage WHERE kind = 'skip'{}",
        where_sql
    );
    let group_sql = format!(
        "SELECT {}, COUNT(*), SUM(prompt_tokens), SUM(completion_tokens), AVG(queue_ms), AVG(latency_ms) \
         FROM usage WHERE kind = 'local' AND (outcome IS NULL OR outcome = 'ok'){} GROUP BY 1 ORDER BY 1",
        key, where_sql
    );

    let local: i64 = conn
        .query_row(&local_sql, rusqlite::params_from_iter(args.iter()), |r| {
            r.get(0)
        })
        .unwrap_or(0);
    let skipped: i64 = conn
        .query_row(&skipped_sql, rusqlite::params_from_iter(args.iter()), |r| {
            r.get(0)
        })
        .unwrap_or(0);

    let groups = match conn.prepare(&group_sql) {
        Ok(mut stmt) => stmt
            .query_map(rusqlite::params_from_iter(args.iter()), |row| {
                let key_val: Option<String> = row.get(0)?;
                let requests: i64 = row.get(1)?;
                let prompt: Option<i64> = row.get(2)?;
                let completion: Option<i64> = row.get(3)?;
                let avg_queue: Option<f64> = row.get(4)?;
                let avg_latency: Option<f64> = row.get(5)?;
                Ok((
                    key_val,
                    requests,
                    prompt,
                    completion,
                    avg_queue,
                    avg_latency,
                ))
            })
            .map(|rows| rows.filter_map(Result::ok).collect::<Vec<_>>())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };

    let groups: Vec<Value> = groups
        .into_iter()
        .map(
            |(key_val, requests, prompt, completion, avg_queue, avg_latency)| {
                json!({
                    "key": key_val.map_or(Value::Null, Value::String),
                    "requests": requests,
                    "prompt_tokens": prompt.unwrap_or(0),
                    "completion_tokens": completion.unwrap_or(0),
                    "avg_queue_ms": python_round(avg_queue.unwrap_or(0.0)),
                    "avg_latency_ms": python_round(avg_latency.unwrap_or(0.0)),
                })
            },
        )
        .collect();

    let roi_sql = format!(
        "SELECT COUNT(*), COALESCE(SUM(prompt_tokens), 0), COALESCE(SUM(completion_tokens), 0), \
         COALESCE(SUM(latency_ms), 0), \
         COALESCE(SUM(CASE WHEN queue_ms < 500 THEN 1 ELSE 0 END), 0), \
         COALESCE(SUM(cached_prompt_tokens), 0) \
         FROM usage WHERE kind = 'local' AND (outcome IS NULL OR outcome = 'ok'){}",
        where_sql
    );
    let mut roi = conn
        .query_row(&roi_sql, rusqlite::params_from_iter(args.iter()), |row| {
            Ok(RoiTotals {
                ok: row.get(0)?,
                prompt: row.get(1)?,
                completion: row.get(2)?,
                latency_ms: row.get(3)?,
                warm: row.get(4)?,
                cached: row.get(5)?,
                ..Default::default()
            })
        })
        .unwrap_or_default();
    roi.cached = roi.cached.min(roi.prompt.max(0));
    let cloud_sql = format!(
        "SELECT COUNT(*), COALESCE(SUM(tokens_in), 0), COALESCE(SUM(tokens_out), 0), \
         COALESCE(SUM(cached_tokens), 0) FROM cloud_usage WHERE 1=1{}",
        where_sql
    );
    if let Ok(row) = conn.query_row(&cloud_sql, rusqlite::params_from_iter(args.iter()), |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
        ))
    }) {
        roi.cloud_requests = row.0;
        roi.cloud_tokens_in = row.1;
        roi.cloud_tokens_out = row.2;
        roi.cloud_cached = row.3;
    }

    let total = local + skipped;
    let mut report = json!({
        "local_requests": local,
        "skipped": skipped,
        "local_ratio": if total > 0 { local as f64 / total as f64 } else { 0.0 },
        "groups": groups,
    });
    merge_roi(&mut report, &roi, in_rate, out_rate);
    report
}

/// Copy the ROI fields into an existing report object (additive only).
fn merge_roi(report: &mut Value, roi: &RoiTotals, in_rate: f64, out_rate: f64) {
    let fields = roi_fields(roi, in_rate, out_rate);
    if let (Some(dst), Some(src)) = (report.as_object_mut(), fields.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
}

fn empty_report(local: i64, skipped: i64) -> Value {
    let total = local + skipped;
    let mut report = json!({
        "local_requests": local,
        "skipped": skipped,
        "local_ratio": if total > 0 { local as f64 / total as f64 } else { 0.0 },
        "groups": [],
    });
    merge_roi(&mut report, &RoiTotals::default(), 0.0, 0.0);
    report
}

/// Python's round(): ties round to the nearest even integer, not away from
/// zero like f64::round. AVG values are non-negative here.
fn python_round(value: f64) -> i64 {
    let frac = value.fract();
    if (frac - 0.5).abs() < f64::EPSILON {
        let floor = value.floor();
        if (floor / 2.0).fract().abs() < f64::EPSILON {
            floor as i64
        } else {
            (floor + 1.0) as i64
        }
    } else {
        value.round() as i64
    }
}

/// Import a legacy usage.jsonl once, then rename it to usage.jsonl.imported.
/// Lines that cannot be parsed (or lack a usable ts) are skipped.
fn import_jsonl(conn: &Connection, state_dir: &Path) {
    let src = state_dir.join("usage.jsonl");
    if !src.exists() {
        return;
    }
    let text = match std::fs::read_to_string(&src) {
        Ok(t) => t,
        Err(_) => return,
    };
    let mut rows: Vec<UsageRecord> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(obj) = value.as_object() else {
            continue;
        };
        let mut record = UsageRecord::default();
        // ts is required and must parse; Python skips the line otherwise.
        let ts_raw = obj.get("ts").and_then(Value::as_str);
        record.ts = ts_raw.and_then(clock::normalize_ts);
        if record.ts.is_none() {
            continue;
        }
        record.kind = match obj.get("kind").and_then(Value::as_str) {
            Some(k) => k.to_string(),
            None => {
                if obj.get("local").and_then(Value::as_bool) == Some(false) {
                    "skip".to_string()
                } else {
                    "local".to_string()
                }
            }
        };
        record.agent = obj.get("agent").and_then(Value::as_str).map(str::to_string);
        record.tag = obj.get("tag").and_then(Value::as_str).map(str::to_string);
        record.model = obj.get("model").and_then(Value::as_str).map(str::to_string);
        record.reason = obj
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_string);
        record.latency_ms = obj.get("latency_ms").and_then(Value::as_i64);
        if record.latency_ms.is_none() {
            if let Some(seconds) = obj.get("seconds").and_then(Value::as_f64) {
                record.latency_ms = Some((seconds * 1000.0) as i64);
            }
        }
        rows.push(record);
    }
    let placeholders = vec!["?"; 20].join(", ");
    let sql = format!("INSERT INTO usage ({}) VALUES ({})", COLUMNS, placeholders);
    for record in &rows {
        let ts = record.ts.clone().unwrap_or_default();
        let kind = if record.kind == "skip" {
            "skip"
        } else {
            "local"
        };
        let agent = match record.agent.as_deref() {
            Some(a) if !a.is_empty() => a.to_string(),
            _ => "unknown".to_string(),
        };
        let _ = conn.execute(
            &sql,
            params![
                ts,
                kind,
                agent,
                record.tag.as_deref(),
                record.model.as_deref(),
                record.slot.as_deref(),
                record.endpoint.as_deref(),
                record.status,
                record.outcome.as_deref(),
                record.prompt_tokens,
                record.completion_tokens,
                record.queue_ms,
                record.latency_ms,
                record.stream as i64,
                record.reason.as_deref(),
                record.ttft_ms,
                record.rounds,
                record.task_id.as_deref(),
                record.clean_first_pass,
                record.cached_prompt_tokens,
            ],
        );
    }
    // os.replace semantics: overwrite any existing target.
    let _ = std::fs::rename(&src, state_dir.join("usage.jsonl.imported"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_state(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("locaility-gateway-usage-{}", name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn report_groups_by_model_and_agent() {
        let state = temp_state("groups");
        let db = UsageDb::new(&state).unwrap();
        db.append(UsageRecord {
            kind: "local".into(),
            agent: Some("tester".into()),
            model: Some("alpha".into()),
            outcome: Some("ok".into()),
            prompt_tokens: Some(10),
            completion_tokens: Some(3),
            queue_ms: Some(100),
            latency_ms: Some(200),
            ..Default::default()
        })
        .await;
        db.append(UsageRecord {
            kind: "local".into(),
            agent: Some("other".into()),
            model: Some("alpha".into()),
            outcome: Some("ok".into()),
            prompt_tokens: Some(4),
            completion_tokens: Some(1),
            queue_ms: Some(300),
            latency_ms: Some(400),
            ..Default::default()
        })
        .await;
        db.append(UsageRecord {
            kind: "skip".into(),
            agent: Some("tester".into()),
            reason: Some("cloud".into()),
            ..Default::default()
        })
        .await;

        let report = db.report(None, "model").await;
        assert_eq!(report["local_requests"], 2);
        assert_eq!(report["skipped"], 1);
        assert!((report["local_ratio"].as_f64().unwrap() - 2.0 / 3.0).abs() < 1e-9);
        let groups = report["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0]["key"], "alpha");
        assert_eq!(groups[0]["requests"], 2);
        assert_eq!(groups[0]["prompt_tokens"], 14);
        assert_eq!(groups[0]["completion_tokens"], 4);
        assert_eq!(groups[0]["avg_queue_ms"], 200);
        assert_eq!(groups[0]["avg_latency_ms"], 300);

        let report = db.report(None, "agent").await;
        let groups = report["groups"].as_array().unwrap();
        let keys: Vec<&str> = groups.iter().map(|g| g["key"].as_str().unwrap()).collect();
        assert_eq!(keys, vec!["other", "tester"]);

        let _ = std::fs::remove_dir_all(&state);
    }

    #[tokio::test]
    async fn failed_outcomes_are_not_local_requests() {
        let state = temp_state("failed");
        let db = UsageDb::new(&state).unwrap();
        db.append(UsageRecord {
            kind: "local".into(),
            model: Some("alpha".into()),
            outcome: Some("backend_error".into()),
            status: Some(502),
            ..Default::default()
        })
        .await;
        let report = db.report(None, "model").await;
        assert_eq!(report["local_requests"], 0);
        assert_eq!(report["groups"].as_array().unwrap().len(), 0);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[tokio::test]
    async fn imports_legacy_jsonl_once() {
        let state = temp_state("jsonl");
        std::fs::write(
            state.join("usage.jsonl"),
            "{\"ts\": \"2026-01-02T03:04:05Z\", \"agent\": \"old\", \"model\": \"alpha\", \"seconds\": 1.5}\n\
             not json\n",
        )
        .unwrap();
        let db = UsageDb::new(&state).unwrap();
        let report = db.report(None, "model").await;
        assert_eq!(report["local_requests"], 1);
        assert_eq!(report["groups"].as_array().unwrap()[0]["prompt_tokens"], 0);
        assert!(!state.join("usage.jsonl").exists());
        assert!(state.join("usage.jsonl.imported").exists());
        // A second open must not import again.
        let db2 = UsageDb::new(&state).unwrap();
        let report = db2.report(None, "model").await;
        assert_eq!(report["local_requests"], 1);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[tokio::test]
    async fn roi_fields_aggregate_over_ok_local_rows() {
        let state = temp_state("roi");
        let db = UsageDb::new(&state).unwrap();
        // Two ok local rows: 1000 prompt + 500 completion tokens, 2000ms total
        // latency, one warm (queue 100) and one cold (queue 900).
        db.append(UsageRecord {
            kind: "local".into(),
            model: Some("alpha".into()),
            outcome: Some("ok".into()),
            prompt_tokens: Some(600),
            completion_tokens: Some(300),
            queue_ms: Some(100),
            latency_ms: Some(1000),
            ..Default::default()
        })
        .await;
        db.append(UsageRecord {
            kind: "local".into(),
            model: Some("alpha".into()),
            outcome: None,
            prompt_tokens: Some(400),
            completion_tokens: Some(200),
            queue_ms: Some(900),
            latency_ms: Some(1000),
            ..Default::default()
        })
        .await;
        // A failed local row and a skip must not affect ROI.
        db.append(UsageRecord {
            kind: "local".into(),
            outcome: Some("backend_error".into()),
            prompt_tokens: Some(9999),
            completion_tokens: Some(9999),
            latency_ms: Some(5000),
            ..Default::default()
        })
        .await;
        db.append(UsageRecord {
            kind: "skip".into(),
            reason: Some("trivial".into()),
            ..Default::default()
        })
        .await;

        let report = db.report_with_rates(None, "model", 3.0, 15.0).await;
        assert_eq!(report["prompt_tokens"], 1000);
        assert_eq!(report["completion_tokens"], 500);
        // 500 completion / 2.0s = 250 tok/s.
        assert!((report["avg_tok_s"].as_f64().unwrap() - 250.0).abs() < 1e-9);
        // 1 of 2 ok rows had queue_ms < 500.
        assert!((report["warm_hit_pct"].as_f64().unwrap() - 50.0).abs() < 1e-9);
        // (1000/1e6)*3 + (500/1e6)*15 = 0.003 + 0.0075 = 0.0105
        assert!((report["est_cloud_saved_usd"].as_f64().unwrap() - 0.0105).abs() < 1e-9);
        // Existing keys unchanged.
        assert_eq!(report["local_requests"], 2);
        assert_eq!(report["skipped"], 1);

        let _ = std::fs::remove_dir_all(&state);
    }

    #[tokio::test]
    async fn roi_zeroes_without_latency_and_empty_db() {
        let state = temp_state("roi-empty");
        let db = UsageDb::new(&state).unwrap();
        let report = db.report(None, "model").await;
        assert_eq!(report["prompt_tokens"], 0);
        assert_eq!(report["avg_tok_s"].as_f64().unwrap(), 0.0);
        assert_eq!(report["warm_hit_pct"].as_f64().unwrap(), 0.0);
        assert_eq!(report["est_cloud_saved_usd"].as_f64().unwrap(), 0.0);
        assert_eq!(report["groups"].as_array().unwrap().len(), 0);

        // Ok local rows with no latency data yield avg_tok_s 0 but still cost.
        db.append(UsageRecord {
            kind: "local".into(),
            prompt_tokens: Some(1_000_000),
            completion_tokens: Some(1_000_000),
            ..Default::default()
        })
        .await;
        let report = db.report(None, "model").await;
        assert_eq!(report["avg_tok_s"].as_f64().unwrap(), 0.0);
        // (1e6/1e6)*3 + (1e6/1e6)*15 = 18
        assert!((report["est_cloud_saved_usd"].as_f64().unwrap() - 18.0).abs() < 1e-9);
        // queue_ms NULL is not a warm hit.
        assert_eq!(report["warm_hit_pct"].as_f64().unwrap(), 0.0);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[tokio::test]
    async fn successful_local_gets_rounds_task_and_effort_row() {
        let state = temp_state("rounds");
        let db = UsageDb::new(&state).unwrap();
        // Two rounds of one task, then a headerless request.
        let mut first = UsageRecord {
            kind: "local".into(),
            agent: Some("tester".into()),
            model: Some("alpha".into()),
            endpoint: Some("/v1/chat/completions".into()),
            outcome: Some("ok".into()),
            task_id: Some("task-a".into()),
            prompt_tokens: Some(10),
            completion_tokens: Some(5),
            latency_ms: Some(100),
            ..Default::default()
        };
        assert!(db.append_record_sync(&mut first));
        assert_eq!(first.rounds, Some(1));
        assert_eq!(first.clean_first_pass, Some(1));
        // Non-stream ttft falls back to latency when unset.
        assert_eq!(first.ttft_ms, Some(100));

        let mut second = UsageRecord {
            kind: "local".into(),
            agent: Some("tester".into()),
            model: Some("alpha".into()),
            endpoint: Some("/v1/chat/completions".into()),
            outcome: Some("ok".into()),
            task_id: Some("task-a".into()),
            prompt_tokens: Some(20),
            completion_tokens: Some(5),
            latency_ms: Some(200),
            ttft_ms: Some(30),
            ..Default::default()
        };
        assert!(db.append_record_sync(&mut second));
        assert_eq!(second.rounds, Some(2));
        assert_eq!(second.clean_first_pass, Some(0));
        // A measured ttft is kept, not overwritten.
        assert_eq!(second.ttft_ms, Some(30));

        // No header: a generated per-request task id, its own single round.
        let mut alone = UsageRecord {
            kind: "local".into(),
            endpoint: Some("/v1/chat/completions".into()),
            outcome: Some("ok".into()),
            latency_ms: Some(50),
            ..Default::default()
        };
        assert!(db.append_record_sync(&mut alone));
        assert_eq!(alone.rounds, Some(1));
        assert_eq!(alone.clean_first_pass, Some(1));
        let alone_task = alone.task_id.clone().expect("generated task id");
        assert_ne!(alone_task, "task-a");

        // The effort row of task-a aggregates both rounds.
        let conn = db.conn.lock().unwrap();
        let (rounds, tokens, agent, clean): (i64, i64, String, i64) = conn
            .query_row(
                "SELECT rounds, tokens, agent, clean_first_pass FROM effort_events WHERE task_id = 'task-a'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            (rounds, tokens, agent.as_str(), clean),
            (2, 40, "tester", 0)
        );
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM effort_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 2);
        drop(conn);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[tokio::test]
    async fn failed_skips_and_embeddings_get_no_rounds_or_effort() {
        let state = temp_state("no-rounds");
        let db = UsageDb::new(&state).unwrap();
        db.append_record(UsageRecord {
            kind: "local".into(),
            outcome: Some("backend_error".into()),
            latency_ms: Some(10),
            ..Default::default()
        })
        .await;
        db.append_record(UsageRecord {
            kind: "skip".into(),
            reason: Some("trivial".into()),
            ..Default::default()
        })
        .await;
        db.append_record(UsageRecord {
            kind: "local".into(),
            endpoint: Some("/v1/embeddings".into()),
            outcome: Some("ok".into()),
            latency_ms: Some(10),
            ..Default::default()
        })
        .await;
        let conn = db.conn.lock().unwrap();
        let effort_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM effort_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(effort_rows, 0);
        let plain: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM usage WHERE rounds IS NULL AND task_id IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(plain, 3);
        drop(conn);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[tokio::test]
    async fn new_db_has_effort_table_and_columns() {
        let state = temp_state("fresh");
        let db = UsageDb::new(&state).unwrap();
        let conn = db.conn.lock().unwrap();
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'effort_events'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 1);
        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(usage)")
            .unwrap()
            .query_map([], |r| r.get(1))
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        for col in ["ttft_ms", "rounds", "task_id", "clean_first_pass"] {
            assert!(cols.iter().any(|c| c == col), "missing column {col}");
        }
        drop(conn);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[tokio::test]
    async fn cached_prompt_tokens_split_and_discount_pricing() {
        let state = temp_state("cached");
        let db = UsageDb::new(&state).unwrap();
        // 2000 prompt tokens, 1000 of them cache hits, 1000 completion tokens.
        db.append(UsageRecord {
            kind: "local".into(),
            model: Some("alpha".into()),
            outcome: Some("ok".into()),
            prompt_tokens: Some(2000),
            completion_tokens: Some(1000),
            cached_prompt_tokens: Some(1000),
            ..Default::default()
        })
        .await;
        let report = db.report_with_rates(None, "model", 3.0, 15.0).await;
        assert_eq!(report["prompt_tokens"], 2000);
        assert_eq!(report["new_prompt_tokens"], 1000);
        assert_eq!(report["cached_prompt_tokens"], 1000);
        assert_eq!(report["is_estimate"], true);
        // (1000/1e6)*3 + (1000/1e6)*3*0.1 + (1000/1e6)*15
        // = 0.003 + 0.0003 + 0.015 = 0.0183 (exact under round4)
        assert!((report["est_cloud_saved_usd"].as_f64().unwrap() - 0.0183).abs() < 1e-9);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn cached_tokens_above_prompt_total_are_clamped() {
        let totals = RoiTotals {
            ok: 1,
            prompt: 10,
            cached: 99,
            ..Default::default()
        };
        let fields = roi_fields(&totals, 3.0, 15.0);
        assert_eq!(fields["cached_prompt_tokens"], 10);
        assert_eq!(fields["new_prompt_tokens"], 0);
    }

    #[tokio::test]
    async fn cloud_usage_rows_aggregate_into_report() {
        let state = temp_state("cloud");
        let db = UsageDb::new(&state).unwrap();
        // Empty cloud_usage: the aggregate keys exist and are zero.
        let report = db.report(None, "model").await;
        assert_eq!(report["cloud_requests"], 0);
        assert_eq!(report["cloud_tokens_in"], 0);
        assert_eq!(report["cloud_tokens_out"], 0);
        assert_eq!(report["cloud_cached_tokens"], 0);

        db.append_cloud(CloudUsageRecord {
            agent: Some("tester".into()),
            task_id: Some("task-a".into()),
            model: Some("cloud-model".into()),
            tokens_in: 1200,
            tokens_out: 300,
            cached_tokens: 200,
            reason: Some("current-facts".into()),
            ..Default::default()
        })
        .await;
        db.append_cloud(CloudUsageRecord {
            agent: Some("tester".into()),
            task_id: Some("task-b".into()),
            tokens_in: 800,
            tokens_out: 100,
            ..Default::default()
        })
        .await;
        let report = db.report(None, "model").await;
        assert_eq!(report["cloud_requests"], 2);
        assert_eq!(report["cloud_tokens_in"], 2000);
        assert_eq!(report["cloud_tokens_out"], 400);
        assert_eq!(report["cloud_cached_tokens"], 200);
        // Local ROI is untouched by cloud rows.
        assert_eq!(report["est_cloud_saved_usd"].as_f64().unwrap(), 0.0);
        let _ = std::fs::remove_dir_all(&state);
    }
}
