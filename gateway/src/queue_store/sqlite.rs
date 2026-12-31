// gateway/src/queue_store/sqlite.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Default crash-durable SQLite WAL queue store (`<state_dir>/queue.db`, mode `0600`).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{params, Connection};

use super::{
    now_ms, PromptStatus, QueueStoreBackend, QueueStoreConfig, QueueStoreError, QueuedPromptRecord,
    DB_FILENAME,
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
  node           TEXT
);
CREATE INDEX IF NOT EXISTS idx_queue_status_time
  ON queue_entries (status, enqueued_at_ms);
";

pub struct SqliteQueueStore {
    conn: Mutex<Connection>,
    path: PathBuf,
    max_entries: usize,
    max_prompt_bytes: usize,
    interrupted_ttl_s: u64,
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
        // Restrict companion WAL/SHM files if already present.
        set_mode(&path.with_extension("db-wal"), 0o600);
        set_mode(&path.with_extension("db-shm"), 0o600);
        let store = Self {
            conn: Mutex::new(conn),
            path,
            max_entries: cfg.max_entries,
            max_prompt_bytes: cfg.max_prompt_bytes,
            interrupted_ttl_s: cfg.interrupted_ttl_s,
        };
        store.prune_expired()?;
        Ok(store)
    }

    fn prune_expired_locked(&self, conn: &Connection) -> Result<usize, QueueStoreError> {
        if self.interrupted_ttl_s == 0 {
            return Ok(0);
        }
        let cutoff = now_ms().saturating_sub((self.interrupted_ttl_s * 1000) as i64);
        let deleted = conn.execute(
            "DELETE FROM queue_entries WHERE status = 'interrupted' AND updated_at_ms < ?1",
            params![cutoff],
        )?;
        Ok(deleted)
    }

    fn prune_expired(&self) -> Result<usize, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_expired_locked(&conn)
    }

    fn enforce_bounds_locked(&self, conn: &Connection) -> Result<(), QueueStoreError> {
        for status in ["queued", "interrupted"] {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM queue_entries WHERE status = ?1",
                params![status],
                |r| r.get(0),
            )?;
            if (count as usize) > self.max_entries {
                conn.execute(
                    "DELETE FROM queue_entries
                     WHERE status = ?1
                       AND request_id NOT IN (
                         SELECT request_id FROM queue_entries
                         WHERE status = ?1
                         ORDER BY enqueued_at_ms ASC, rowid ASC
                         LIMIT ?2
                       )",
                    params![status, self.max_entries as i64],
                )?;
            }
        }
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
    Ok(QueuedPromptRecord {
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
    })
}

fn list_status(
    conn: &Connection,
    status: PromptStatus,
    descending: bool,
) -> rusqlite::Result<Vec<QueuedPromptRecord>> {
    let sql = if descending {
        "SELECT request_id, model, endpoint, agent, task_id, step, steps_declared,
                prompt_preview, prompt_full, status, enqueued_at_ms, updated_at_ms, slot, node
         FROM queue_entries
         WHERE status = ?1
         ORDER BY updated_at_ms DESC, rowid DESC"
    } else {
        "SELECT request_id, model, endpoint, agent, task_id, step, steps_declared,
                prompt_preview, prompt_full, status, enqueued_at_ms, updated_at_ms, slot, node
         FROM queue_entries
         WHERE status = ?1
         ORDER BY enqueued_at_ms ASC, rowid ASC"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params![status.as_str()], row_to_record)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
}

impl QueueStoreBackend for SqliteQueueStore {
    fn enqueue(&self, record: &QueuedPromptRecord) -> Result<(), QueueStoreError> {
        let rec = record.bounded(self.max_prompt_bytes);
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO queue_entries (
               request_id, model, endpoint, agent, task_id, step, steps_declared,
               prompt_preview, prompt_full, status, enqueued_at_ms, updated_at_ms, slot, node
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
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
               node=excluded.node",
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
            ],
        )?;
        self.enforce_bounds_locked(&conn)?;
        self.prune_expired_locked(&conn)?;
        set_mode(&self.path, 0o600);
        Ok(())
    }

    fn mark_running(
        &self,
        request_id: &str,
        slot: &str,
        node: &str,
    ) -> Result<(), QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "UPDATE queue_entries
             SET status = 'running', slot = ?2, node = ?3, updated_at_ms = ?4
             WHERE request_id = ?1",
            params![request_id, slot, node, now_ms()],
        )?;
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
        Ok(list_status(&conn, PromptStatus::Queued, false)?)
    }

    fn list_interrupted(&self) -> Result<Vec<QueuedPromptRecord>, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_expired_locked(&conn)?;
        Ok(list_status(&conn, PromptStatus::Interrupted, true)?)
    }

    fn recover_interrupted(&self) -> Result<usize, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        let changed = conn.execute(
            "UPDATE queue_entries
             SET status = 'interrupted', updated_at_ms = ?1
             WHERE status IN ('queued', 'running')",
            params![now],
        )?;
        self.prune_expired_locked(&conn)?;
        self.enforce_bounds_locked(&conn)?;
        Ok(changed)
    }

    fn dismiss_interrupted(&self, request_id: &str) -> Result<bool, QueueStoreError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let rows = conn.execute(
            "DELETE FROM queue_entries WHERE request_id = ?1 AND status = 'interrupted'",
            params![request_id],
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
