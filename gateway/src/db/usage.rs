// gateway/src/db/usage.rs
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
use serde_json::Value;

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
  cached_prompt_tokens INTEGER, is_retry INTEGER
);
CREATE INDEX IF NOT EXISTS usage_ts ON usage (ts);
CREATE INDEX IF NOT EXISTS usage_model ON usage (model, ts);
CREATE INDEX IF NOT EXISTS usage_agent ON usage (agent, ts);
CREATE INDEX IF NOT EXISTS usage_task ON usage (task_id);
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
  reason TEXT,
  escalation INTEGER NOT NULL DEFAULT 0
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

const COLUMNS: &str = "ts, kind, agent, tag, model, slot, endpoint, status, outcome, prompt_tokens, completion_tokens, queue_ms, latency_ms, stream, reason, ttft_ms, rounds, task_id, clean_first_pass, cached_prompt_tokens, is_retry";

const CLOUD_COLUMNS: &str =
    "ts, agent, task_id, model, tag, tokens_in, tokens_out, cached_tokens, reason, escalation";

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
    /// 1 when this local generation is a fix-loop retry (rounds > 1), 0 for
    /// first-pass local work, NULL on older rows (derived from `rounds > 1`).
    pub is_retry: Option<i64>,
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
            is_retry: None,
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
    /// True when this cloud call escalated a task that already ran locally or
    /// was explicitly tagged as an escalation (issue #56).
    pub escalation: bool,
}

/// SQLite-backed usage log. Cheap to clone (an Arc inside).
#[derive(Clone)]
pub struct UsageDb {
    pub(crate) conn: Arc<Mutex<Connection>>,
    pub(crate) state_dir: std::path::PathBuf,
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
            crate::db_pragmas::apply_lean_pragmas(&conn)?;
            crate::schema::migrate_usage_db(&conn)?;
        }
        import_jsonl(&conn, state_dir);
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            state_dir: state_dir.to_path_buf(),
        })
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Insert one record on a blocking thread. Returns false on failure
    /// (never panics), matching the reference which swallows storage errors.
    pub async fn append(&self, record: UsageRecord) -> bool {
        if !crate::setup::enforce::usage_log_enabled(&self.state_dir) {
            // preferences.usage_log is off: skip the write, but report success
            // so callers do not treat it as a storage failure.
            return true;
        }
        let conn = self.conn.clone();
        let state_dir = self.state_dir.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
            let ok = insert_record(&conn, &record);
            if ok {
                crate::scorecard::feedback::on_local_usage_recorded(&conn, &state_dir, &record);
            }
            ok
        })
        .await
        .unwrap_or(false)
    }

    /// Synchronous insert for paths that cannot await (a streaming response
    /// body that is dropped mid-flight). Errors are swallowed, like `append`.
    pub fn append_sync(&self, record: &UsageRecord) -> bool {
        if !crate::setup::enforce::usage_log_enabled(&self.state_dir) {
            // preferences.usage_log is off: skip the write, but report success
            // so callers do not treat it as a storage failure.
            return true;
        }
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let ok = insert_record(&conn, record);
        if ok {
            crate::scorecard::feedback::on_local_usage_recorded(&conn, &self.state_dir, record);
        }
        ok
    }

    /// Insert a finished request record through the full recording path:
    /// successful local generations also get task rounds, ttft fallback and an
    /// effort_events row (see `record_successful_local`). Skips, failures and
    /// embeddings insert plainly, like `append`.
    pub async fn append_record(&self, record: UsageRecord) -> bool {
        self.append_record_with_joint(record, None).await
    }

    pub async fn append_record_with_joint(
        &self,
        record: UsageRecord,
        passive_joint: Option<(String, String)>,
    ) -> bool {
        if !crate::setup::enforce::usage_log_enabled(&self.state_dir) {
            return true;
        }
        let conn = self.conn.clone();
        let state_dir = self.state_dir.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
            let mut record = record;
            let ok = record_successful_local(&conn, &mut record);
            if ok {
                crate::scorecard::feedback::on_local_usage_recorded_with_joint(
                    &conn,
                    &state_dir,
                    &record,
                    passive_joint.as_ref(),
                );
            }
            ok
        })
        .await
        .unwrap_or(false)
    }

    /// Synchronous `append_record` for paths that cannot await.
    pub fn append_record_sync(&self, record: &mut UsageRecord) -> bool {
        self.append_record_sync_with_joint(record, None)
    }

    pub fn append_record_sync_with_joint(
        &self,
        record: &mut UsageRecord,
        passive_joint: Option<&(String, String)>,
    ) -> bool {
        if !crate::setup::enforce::usage_log_enabled(&self.state_dir) {
            return true;
        }
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let ok = record_successful_local(&conn, record);
        if ok {
            crate::scorecard::feedback::on_local_usage_recorded_with_joint(
                &conn,
                &self.state_dir,
                record,
                passive_joint,
            );
        }
        ok
    }

    /// Insert one recorded cloud-usage row (issue #18). Returns false on
    /// failure, never panics, like `append`.
    pub async fn append_cloud(&self, record: CloudUsageRecord) -> bool {
        if !crate::setup::enforce::usage_log_enabled(&self.state_dir) {
            // preferences.usage_log is off: skip the write, but report success
            // so callers do not treat it as a storage failure.
            return true;
        }
        let conn = self.conn.clone();
        let state_dir = self.state_dir.clone();
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
            let is_esc = record.escalation
                || record
                    .reason
                    .as_deref()
                    .is_some_and(|r| r.to_ascii_lowercase().contains("escalat"));
            let ok = insert_cloud_record(&conn, &record);
            if ok {
                crate::scorecard::feedback::on_cloud_usage_recorded(
                    &conn, &state_dir, &record, is_esc,
                );
            }
            ok
        })
        .await
        .unwrap_or(false)
    }

    /// Synchronous `append_cloud` for the CLI, which cannot await.
    pub fn append_cloud_sync(&self, record: &CloudUsageRecord) -> bool {
        if !crate::setup::enforce::usage_log_enabled(&self.state_dir) {
            // preferences.usage_log is off: skip the write, but report success
            // so callers do not treat it as a storage failure.
            return true;
        }
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let is_esc = record.escalation
            || record
                .reason
                .as_deref()
                .is_some_and(|r| r.to_ascii_lowercase().contains("escalat"));
        let ok = insert_cloud_record(&conn, record);
        if ok {
            crate::scorecard::feedback::on_cloud_usage_recorded(
                &conn,
                &self.state_dir,
                record,
                is_esc,
            );
        }
        ok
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
        let state_dir = self.state_dir.clone();
        let key = group_expr(group_by).to_string();
        let since = since_epoch.map(|epoch| clock::epoch_to_utc_iso(epoch as i64));
        tokio::task::spawn_blocking(move || {
            let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
            build_report(
                &conn,
                Some(&state_dir),
                &key,
                since.as_deref(),
                in_rate,
                out_rate,
            )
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
                is_retry: row.get(20)?,
            })
        })
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    /// Aggregate cloud usage and escalation totals since `since_epoch` (UTC)
    /// for CLI usage reporting (`llm-ask usage`, issue #56).
    pub(crate) fn cloud_totals_since(&self, since_epoch: Option<i64>) -> CloudTotals {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let since = since_epoch.map(clock::epoch_to_utc_iso);
        roi::query_cloud_totals(&conn, since.as_deref())
    }

    /// Aggregate per-model priced `(cloud_spend_usd, escalation_spend_usd)`
    /// since `since_epoch` (UTC) for CLI usage reporting.
    pub(crate) fn cloud_spend_since(
        &self,
        since_epoch: Option<i64>,
        fallback_in: f64,
        fallback_out: f64,
    ) -> (f64, f64) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let since = since_epoch.map(clock::epoch_to_utc_iso);
        roi::query_cloud_spend_usd(
            &conn,
            since.as_deref(),
            Some(&self.state_dir),
            fallback_in,
            fallback_out,
        )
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
    let placeholders = vec!["?"; 21].join(", ");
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
            record.is_retry,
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
    let is_escalation = record.escalation
        || record
            .reason
            .as_deref()
            .is_some_and(|r| r.to_ascii_lowercase().contains("escalat"));
    let placeholders = ["?"; 10].join(", ");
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
            i64::from(is_escalation),
        ],
    )
    .is_ok()
}

/// A successful local generation row: not a skip, and not a failed outcome.
/// The same definition the reports and the rounds counter use.
const OK_LOCAL: &str = "kind = 'local' AND (outcome IS NULL OR outcome = 'ok')";

/// The number of earlier successful local rows with the same task_id, counting
/// only rows after the retry-reset baseline. The caller adds 1 for the row
/// that is about to be inserted.
fn count_task_rounds(conn: &Connection, task_id: &str) -> i64 {
    let baseline = retry_baseline_usage_id(conn);
    conn.query_row(
        &format!(
            "SELECT COUNT(*) FROM usage WHERE task_id = ?1 AND id > ?2 AND {}",
            OK_LOCAL
        ),
        params![task_id, baseline],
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
    record.is_retry = Some(i64::from(rounds > 1));
    if !insert_record(conn, record) {
        return false;
    }
    if record.agent.as_deref() != Some("locaility-bench") {
        upsert_effort(conn, &task_id, rounds);
    }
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

#[path = "usage_bench.rs"]
pub(crate) mod bench;
use bench::retry_baseline_usage_id;
pub(crate) use bench::{is_benchmark_traffic, BENCHMARK_SQL};

#[path = "usage_roi.rs"]
mod roi;

#[cfg(test)]
pub use roi::roi_fields;
use roi::{build_report, empty_report, import_jsonl};
pub use roi::{price_local_savings, roi_fields_with_cloud_spend, RoiTotals};
pub(crate) use roi::{query_cloud_totals, round4, CloudTotals};

#[path = "usage_interrupted.rs"]
mod interrupted;

#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
