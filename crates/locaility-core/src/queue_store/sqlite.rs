// crates/locaility-core/src/queue_store/sqlite.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Default crash-durable SQLite WAL queue store (`<state_dir>/queue.db`, mode `0600`).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};

use super::completion::{
    apply_attach_retry, collapse_duplicate_interrupted, ensure_record_uuid, is_endpoint_replayable,
    BulkDismissResult, BulkDismissTarget, ClaimRetryOutcome, DismissSingleOutcome,
};
use super::{
    now_ms, truncate_utf8, PromptStatus, QueueStoreBackend, QueueStoreConfig, QueueStoreError,
    QueuedPromptRecord, DB_FILENAME,
};

const SQL_SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS schema_version (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  version INTEGER NOT NULL
);
INSERT OR IGNORE INTO schema_version (id, version) VALUES (1, 1);
CREATE TABLE IF NOT EXISTS queue_entries (
  request_id     TEXT PRIMARY KEY,
  model          TEXT NOT NULL,
  endpoint       TEXT NOT NULL DEFAULT '',
  agent          TEXT NOT NULL DEFAULT '',
  task_id        TEXT,
  step           INTEGER,
  steps_declared INTEGER,
  prompt_preview TEXT NOT NULL DEFAULT '',
  prompt_full    TEXT NOT NULL DEFAULT '',
  status         TEXT NOT NULL,
  enqueued_at_ms INTEGER NOT NULL,
  updated_at_ms  INTEGER NOT NULL,
  slot           TEXT,
  node           TEXT,
  prompt_uuid    TEXT,
  retry_count    INTEGER NOT NULL DEFAULT 0,
  replay_body    TEXT,
  retry_output   TEXT
);
CREATE INDEX IF NOT EXISTS idx_queue_status_time
  ON queue_entries (status, enqueued_at_ms);
";

const SELECT_COLS: &str = "\
request_id, model, endpoint, agent, task_id, step, steps_declared, \
prompt_preview, prompt_full, status, enqueued_at_ms, updated_at_ms, slot, node, \
prompt_uuid, retry_count, replay_body, retry_output";

pub struct SqliteQueueStore {
    conn: Mutex<Connection>,
    path: PathBuf,
    max_entries: usize,
    max_prompt_bytes: usize,
    interrupted_ttl_s: u64,
    completed_ttl_s: u64,
}

impl SqliteQueueStore {
    /// Open or create `<state_dir>/queue.db` in WAL mode with `0600` file permissions.
    pub fn open(state_dir: &Path, cfg: &QueueStoreConfig) -> Result<Self, QueueStoreError> {
        std::fs::create_dir_all(state_dir)?;
        let path = state_dir.join(DB_FILENAME);
        ensure_private_file(&path)?;
        let conn = Connection::open(&path)?;
        set_mode(&path, 0o600);
        crate::db_pragmas::apply_lean_pragmas(&conn).map_err(QueueStoreError::Config)?;
        conn.execute_batch(SQL_SCHEMA)?;
        crate::schema::migrate_queue_db(&conn).map_err(QueueStoreError::Config)?;
        set_mode(&path.with_extension("db-wal"), 0o600);
        set_mode(&path.with_extension("db-shm"), 0o600);
        let store = Self {
            conn: Mutex::new(conn),
            path,
            max_entries: cfg.max_entries,
            max_prompt_bytes: cfg.max_prompt_bytes,
            interrupted_ttl_s: cfg.interrupted_ttl_s,
            completed_ttl_s: cfg.effective_completed_ttl_s(),
        };
        store.prune_expired()?;
        Ok(store)
    }

    fn prune_expired_locked(&self, conn: &Connection) -> Result<usize, QueueStoreError> {
        let now = now_ms();
        let mut deleted = 0usize;
        if self.interrupted_ttl_s > 0 {
            let cutoff = now.saturating_sub((self.interrupted_ttl_s.saturating_mul(1_000)) as i64);
            deleted += conn.execute(
                "DELETE FROM queue_entries WHERE status = 'interrupted' AND updated_at_ms < ?1",
                params![cutoff],
            )?;
        }
        if self.completed_ttl_s > 0 {
            let cutoff = now.saturating_sub((self.completed_ttl_s.saturating_mul(1_000)) as i64);
            deleted += conn.execute(
                "DELETE FROM queue_entries WHERE status = 'interrupted_complete' AND updated_at_ms < ?1",
                params![cutoff],
            )?;
        }
        Ok(deleted)
    }

    fn prune_expired(&self) -> Result<usize, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_expired_locked(&conn)
    }

    fn enforce_bounds_locked(&self, conn: &Connection) -> Result<(), QueueStoreError> {
        let q_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM queue_entries WHERE status = 'queued'",
            [],
            |r| r.get(0),
        )?;
        if (q_count as usize) > self.max_entries {
            conn.execute(
                "DELETE FROM queue_entries
                 WHERE status = 'queued'
                   AND request_id NOT IN (
                     SELECT request_id FROM queue_entries
                     WHERE status = 'queued'
                     ORDER BY enqueued_at_ms ASC, rowid ASC
                     LIMIT ?1
                   )",
                params![self.max_entries as i64],
            )?;
        }
        let i_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM queue_entries
             WHERE status IN ('interrupted', 'interrupted_complete')",
            [],
            |r| r.get(0),
        )?;
        if (i_count as usize) > self.max_entries {
            conn.execute(
                "DELETE FROM queue_entries
                 WHERE status IN ('interrupted', 'interrupted_complete')
                   AND request_id NOT IN (
                     SELECT request_id FROM queue_entries
                     WHERE status IN ('interrupted', 'interrupted_complete')
                     ORDER BY updated_at_ms DESC, enqueued_at_ms DESC, rowid DESC
                     LIMIT ?1
                   )",
                params![self.max_entries as i64],
            )?;
        }
        Ok(())
    }

    fn upsert_locked(&self, conn: &Connection, rec: &QueuedPromptRecord) -> rusqlite::Result<()> {
        conn.execute(
            "INSERT INTO queue_entries (
               request_id, model, endpoint, agent, task_id, step, steps_declared,
               prompt_preview, prompt_full, status, enqueued_at_ms, updated_at_ms, slot, node,
               prompt_uuid, retry_count, replay_body, retry_output
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
             ON CONFLICT(request_id) DO UPDATE SET
               model=excluded.model,
               endpoint=excluded.endpoint,
               agent=excluded.agent,
               task_id=excluded.task_id,
               step=excluded.step,
               steps_declared=excluded.steps_declared,
               prompt_preview=excluded.prompt_preview,
               prompt_full=excluded.prompt_full,
               status=excluded.status,
               enqueued_at_ms=excluded.enqueued_at_ms,
               updated_at_ms=excluded.updated_at_ms,
               slot=excluded.slot,
               node=excluded.node,
               prompt_uuid=excluded.prompt_uuid,
               retry_count=excluded.retry_count,
               replay_body=excluded.replay_body,
               retry_output=excluded.retry_output",
            params![
                rec.request_id,
                rec.model,
                rec.endpoint,
                rec.agent,
                rec.task_id,
                rec.step,
                rec.steps_declared,
                rec.prompt_preview,
                rec.prompt_full,
                rec.status.as_str(),
                rec.enqueued_at_ms,
                rec.updated_at_ms,
                rec.slot,
                rec.node,
                rec.prompt_uuid,
                i64::from(rec.retry_count),
                rec.replay_body,
                rec.retry_output,
            ],
        )?;
        Ok(())
    }
}

fn ensure_private_file(path: &Path) -> Result<(), std::io::Error> {
    if path.exists() {
        set_mode(path, 0o600);
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
    }
    #[cfg(not(unix))]
    {
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path)?;
    }
    Ok(())
}

fn set_mode(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.exists() {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
}

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<QueuedPromptRecord> {
    let status_s: String = row.get("status")?;
    let raw_uuid: Option<String> = row.get("prompt_uuid")?;
    let raw_retries: Option<i64> = row.get("retry_count")?;
    let mut rec = QueuedPromptRecord {
        request_id: row.get("request_id")?,
        model: row.get("model")?,
        endpoint: row.get("endpoint")?,
        agent: row.get("agent")?,
        task_id: row.get("task_id")?,
        step: row.get("step")?,
        steps_declared: row.get("steps_declared")?,
        prompt_preview: row.get("prompt_preview")?,
        prompt_full: row.get("prompt_full")?,
        status: PromptStatus::parse(&status_s),
        enqueued_at_ms: row.get("enqueued_at_ms")?,
        updated_at_ms: row.get("updated_at_ms")?,
        slot: row.get("slot")?,
        node: row.get("node")?,
        prompt_uuid: raw_uuid.unwrap_or_default(),
        retry_count: raw_retries.unwrap_or(0).max(0) as u32,
        replay_body: row.get("replay_body")?,
        retry_output: row.get("retry_output")?,
    };
    ensure_record_uuid(&mut rec);
    Ok(rec)
}

fn load_by_id(conn: &Connection, request_id: &str) -> rusqlite::Result<Option<QueuedPromptRecord>> {
    let sql = format!("SELECT {SELECT_COLS} FROM queue_entries WHERE request_id = ?1");
    conn.query_row(&sql, params![request_id], row_to_record)
        .optional()
}

fn list_interrupted_locked(conn: &Connection) -> rusqlite::Result<Vec<QueuedPromptRecord>> {
    let sql = format!(
        "SELECT {SELECT_COLS} FROM queue_entries
         WHERE status IN ('interrupted', 'interrupted_retrying', 'interrupted_complete')
         ORDER BY updated_at_ms DESC, rowid DESC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], row_to_record)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
}

impl QueueStoreBackend for SqliteQueueStore {
    fn enqueue_or_attach_retry(
        &self,
        record: &QueuedPromptRecord,
    ) -> Result<(String, bool), QueueStoreError> {
        let mut rec = record.bounded(self.max_prompt_bytes);
        ensure_record_uuid(&mut rec);
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let find_sql = format!(
            "SELECT {SELECT_COLS} FROM queue_entries
             WHERE prompt_uuid = ?1
               AND status IN ('interrupted', 'interrupted_complete')
             ORDER BY updated_at_ms DESC, rowid DESC
             LIMIT 1"
        );
        let existing: Option<QueuedPromptRecord> = conn
            .query_row(&find_sql, params![rec.prompt_uuid], row_to_record)
            .optional()?;
        if let Some(mut cur) = existing {
            apply_attach_retry(&mut cur, &rec, now_ms());
            self.upsert_locked(&conn, &cur)?;
            set_mode(&self.path, 0o600);
            return Ok((cur.request_id, true));
        }
        let id = rec.request_id.clone();
        self.upsert_locked(&conn, &rec)?;
        self.enforce_bounds_locked(&conn)?;
        self.prune_expired_locked(&conn)?;
        set_mode(&self.path, 0o600);
        Ok((id, false))
    }

    fn mark_running(
        &self,
        request_id: &str,
        slot: &str,
        node: &str,
        preserve_retrying: bool,
    ) -> Result<(), QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        if preserve_retrying {
            conn.execute(
                "UPDATE queue_entries
                 SET slot = ?2, node = ?3, updated_at_ms = ?4
                 WHERE request_id = ?1",
                params![request_id, slot, node, now_ms()],
            )?;
        } else {
            conn.execute(
                "UPDATE queue_entries
                 SET status = 'running', slot = ?2, node = ?3, updated_at_ms = ?4
                 WHERE request_id = ?1",
                params![request_id, slot, node, now_ms()],
            )?;
        }
        Ok(())
    }

    fn remove(&self, request_id: &str) -> Result<bool, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let rows = conn.execute(
            "DELETE FROM queue_entries WHERE request_id = ?1",
            params![request_id],
        )?;
        Ok(rows > 0)
    }

    fn list_upcoming(&self) -> Result<Vec<QueuedPromptRecord>, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_expired_locked(&conn)?;
        let sql = format!(
            "SELECT {SELECT_COLS} FROM queue_entries
             WHERE status = 'queued'
             ORDER BY enqueued_at_ms ASC, rowid ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_record)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn list_interrupted(&self) -> Result<Vec<QueuedPromptRecord>, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_expired_locked(&conn)?;
        Ok(list_interrupted_locked(&conn)?)
    }

    fn recover_interrupted(&self) -> Result<usize, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        let changed = conn.execute(
            "UPDATE queue_entries
             SET status = 'interrupted', updated_at_ms = ?1
             WHERE status IN ('queued', 'running', 'interrupted_retrying')",
            params![now],
        )?;
        let all_int = list_interrupted_locked(&conn)?;
        let (winners, dropped) = collapse_duplicate_interrupted(all_int);
        for id in &dropped {
            conn.execute(
                "DELETE FROM queue_entries WHERE request_id = ?1",
                params![id],
            )?;
        }
        for w in &winners {
            conn.execute(
                "UPDATE queue_entries
                 SET prompt_uuid = ?2, retry_count = ?3, status = ?4,
                     replay_body = COALESCE(?5, replay_body),
                     retry_output = COALESCE(?6, retry_output)
                 WHERE request_id = ?1",
                params![
                    w.request_id,
                    w.prompt_uuid,
                    i64::from(w.retry_count),
                    w.status.as_str(),
                    w.replay_body,
                    w.retry_output,
                ],
            )?;
        }
        self.prune_expired_locked(&conn)?;
        self.enforce_bounds_locked(&conn)?;
        Ok(changed)
    }

    fn dismiss_interrupted_checked(
        &self,
        request_id: &str,
    ) -> Result<DismissSingleOutcome, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = load_by_id(&conn, request_id)? else {
            return Ok(DismissSingleOutcome::NotFound);
        };
        match rec.status {
            PromptStatus::InterruptedRetrying => Ok(DismissSingleOutcome::CurrentlyRetrying),
            PromptStatus::Interrupted | PromptStatus::InterruptedComplete => {
                conn.execute(
                    "DELETE FROM queue_entries WHERE request_id = ?1",
                    params![request_id],
                )?;
                Ok(DismissSingleOutcome::Dismissed)
            }
            PromptStatus::Queued | PromptStatus::Running => Ok(DismissSingleOutcome::NotFound),
        }
    }

    fn dismiss_interrupted_batch(
        &self,
        target: &BulkDismissTarget,
    ) -> Result<BulkDismissResult, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut res = BulkDismissResult::default();
        let rows = list_interrupted_locked(&conn)?;
        let candidate_ids: Vec<String> = match target {
            BulkDismissTarget::All => rows.into_iter().map(|r| r.request_id).collect(),
            BulkDismissTarget::Ids(ids) => ids.clone(),
        };
        for id in candidate_ids {
            let Some(rec) = load_by_id(&conn, &id)? else {
                continue;
            };
            match rec.status {
                PromptStatus::InterruptedRetrying => {
                    res.skipped_retrying += 1;
                }
                PromptStatus::Interrupted | PromptStatus::InterruptedComplete => {
                    let n = conn.execute(
                        "DELETE FROM queue_entries WHERE request_id = ?1",
                        params![id],
                    )?;
                    if n > 0 {
                        res.dismissed_ids.push(id);
                    }
                }
                PromptStatus::Queued | PromptStatus::Running => {}
            }
        }
        Ok(res)
    }

    fn mark_interrupted_complete(
        &self,
        request_ids: &[String],
        output: Option<&str>,
    ) -> Result<usize, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let bounded_out = output
            .filter(|s| !s.is_empty())
            .map(|s| truncate_utf8(s, self.max_prompt_bytes));
        let now = now_ms();
        let mut count = 0usize;
        for id in request_ids {
            let rows = conn.execute(
                "UPDATE queue_entries
                 SET status = 'interrupted_complete',
                     retry_output = COALESCE(?2, retry_output),
                     updated_at_ms = ?3
                 WHERE request_id = ?1 AND status = 'interrupted'",
                params![id, bounded_out, now],
            )?;
            count += rows;
        }
        Ok(count)
    }

    fn claim_for_forced_retry(
        &self,
        request_id: &str,
        model_override: Option<&str>,
    ) -> Result<ClaimRetryOutcome, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut rec) = load_by_id(&conn, request_id)? else {
            return Ok(ClaimRetryOutcome::NotFound);
        };
        match rec.status {
            PromptStatus::InterruptedRetrying => Ok(ClaimRetryOutcome::AlreadyRetrying),
            PromptStatus::InterruptedComplete => Ok(ClaimRetryOutcome::AlreadyComplete),
            PromptStatus::Interrupted => {
                if !is_endpoint_replayable(&rec.endpoint, rec.replay_body.is_some()) {
                    return Ok(ClaimRetryOutcome::NonReplayable);
                }
                if let Some(m) = model_override.map(str::trim).filter(|s| !s.is_empty()) {
                    rec.model = m.to_string();
                }
                rec.status = PromptStatus::InterruptedRetrying;
                rec.retry_count = rec.retry_count.saturating_add(1);
                rec.updated_at_ms = now_ms();
                conn.execute(
                    "UPDATE queue_entries
                     SET status = 'interrupted_retrying',
                         retry_count = ?2,
                         updated_at_ms = ?3,
                         prompt_uuid = ?4,
                         model = ?5
                     WHERE request_id = ?1",
                    params![
                        request_id,
                        i64::from(rec.retry_count),
                        rec.updated_at_ms,
                        rec.prompt_uuid,
                        rec.model,
                    ],
                )?;
                Ok(ClaimRetryOutcome::Claimed(Box::new(rec)))
            }
            PromptStatus::Queued | PromptStatus::Running => Ok(ClaimRetryOutcome::NotFound),
        }
    }

    fn finish_interrupted_retry(
        &self,
        request_id: &str,
        succeeded: bool,
        output: Option<&str>,
    ) -> Result<bool, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let next_status = if succeeded {
            PromptStatus::InterruptedComplete.as_str()
        } else {
            PromptStatus::Interrupted.as_str()
        };
        let bounded_out = output
            .filter(|s| !s.is_empty())
            .map(|s| truncate_utf8(s, self.max_prompt_bytes));
        let rows = conn.execute(
            "UPDATE queue_entries
             SET status = ?2,
                 retry_output = COALESCE(?3, retry_output),
                 updated_at_ms = ?4
             WHERE request_id = ?1
               AND status IN ('interrupted', 'interrupted_retrying', 'interrupted_complete')",
            params![request_id, next_status, bounded_out, now_ms()],
        )?;
        Ok(rows > 0)
    }

    fn compact(&self) -> Result<(), QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.prune_expired_locked(&conn)?;
        crate::db_pragmas::promote_incremental_vacuum(&conn).map_err(QueueStoreError::Backend)?;
        let _ = crate::db_pragmas::incremental_compact(&conn, 0, true)
            .map_err(QueueStoreError::Backend)?;
        Ok(())
    }

    fn reset_all(&self) -> Result<usize, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let deleted = conn.execute("DELETE FROM queue_entries", [])?;
        crate::db_pragmas::promote_incremental_vacuum(&conn).map_err(QueueStoreError::Backend)?;
        let _ = crate::db_pragmas::incremental_compact(&conn, 0, true)
            .map_err(QueueStoreError::Backend)?;
        Ok(deleted)
    }

    fn backup_sqlite_to(&self, dest: &Path) -> Result<bool, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        if dest.exists() {
            std::fs::remove_file(dest)?;
        }
        let dest_str = dest.to_string_lossy();
        conn.execute("VACUUM INTO ?1", params![dest_str.as_ref()])?;
        set_mode(dest, 0o600);
        Ok(true)
    }

    fn backend_name(&self) -> &'static str {
        "sqlite"
    }
}
