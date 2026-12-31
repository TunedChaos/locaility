// gateway/src/task_holds.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Persistent per-slot task holds and the FIFO task queue (issue #16). A
//! request carrying X-LOCAILITY-Task claims the slot it dispatches to for the
//! whole task: the claim survives fix rounds, heavy-job unloads, and gateway
//! restarts. It ends when the task finishes, completes its declared steps,
//! reaches the fix-round cap, or is released explicitly (llm-use release/down,
//! POST /admin/tasks/{id}/release).
//!
//! Holds live in the task_holds table and blocked tasks in the task_queue
//! table, both created by the TASK_TABLE_DDL that usage.rs owns and applies on
//! every open, so an existing database picks the tables up as an additive
//! migration. The connection follows usage.rs: one Connection behind a Mutex,
//! queries on spawn_blocking threads, and sync variants for paths that cannot
//! await (StreamFinalizer::finalize runs in sync context).

use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection};
use serde_json::{json, Value};

use crate::scheduler::epoch_now;
use crate::usage::TASK_TABLE_DDL;

/// What one request's task headers declare (extracted once per request in
/// proxy.rs). `id` is the X-LOCAILITY-Task value; `pid` is the owner's process
/// id, recorded for crash detection on local holds; `steps_declared` and
/// `step` are the optional X-LOCAILITY-Task-Steps count and the
/// X-LOCAILITY-Task-Step progress marker.
pub struct TaskRequest {
    pub id: String,
    pub pid: Option<u32>,
    pub steps_declared: Option<i64>,
    pub step: Option<i64>,
}

/// One sweep pass: the (task, slot) holds that expired and the task ids whose
/// stale queue tickets were pruned.
#[derive(Debug, Default)]
pub struct SweepResult {
    pub freed: Vec<(String, String)>,
    pub pruned: Vec<String>,
}

/// True when the owning process is still running. The check reads /proc, which
/// exists on every platform the gateway targets; a missing entry means the
/// process is gone and its hold enters the crash grace window.
fn process_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Persistent task holds and the FIFO task queue, backed by the task_holds and
/// task_queue tables in the gateway's locaility.db. Cloning is cheap (the
/// connection is an Arc behind a Mutex), which lets the async wrappers hand an
/// owned copy to spawn_blocking.
#[derive(Clone)]
pub struct TaskHolds {
    /// The SQLite connection behind a Mutex. `pub(crate)` so tests in other
    /// modules (reaper) can seed rows; production code goes through the methods.
    pub(crate) conn: Arc<Mutex<Connection>>,
    /// Safety expiry with no activity, for holds of any kind.
    hold_expiry_s: i64,
    /// Grace after a local owner process is gone before its hold expires.
    crash_grace_s: i64,
    /// Expiry for remote holds (no local pid), driven by heartbeats.
    heartbeat_expiry_s: i64,
    /// How long a queued ticket survives without a reconnect before pruning.
    queue_grace_s: i64,
    /// Fix-round cap: a task auto-releases once it has finalized this many
    /// rounds, handing off to cloud review.
    fix_round_cap: i64,
}

impl TaskHolds {
    /// Open (or create) the task tables at `db_path`, applying the same pragmas
    /// as UsageDb::new. The DDL is idempotent, so an existing database picks
    /// the task tables up without a migration step.
    pub fn new(
        db_path: &Path,
        hold_expiry_s: i64,
        crash_grace_s: i64,
        heartbeat_expiry_s: i64,
        queue_grace_s: i64,
        fix_round_cap: i64,
    ) -> Result<Self, String> {
        let conn = Connection::open(db_path)
            .map_err(|e| format!("cannot open {}: {}", db_path.display(), e))?;
        {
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
                 PRAGMA foreign_keys = ON;
                 PRAGMA busy_timeout = 5000;",
            )
            .map_err(|e| format!("pragma batch failed: {}", e))?;
            conn.execute_batch(TASK_TABLE_DDL)
                .map_err(|e| format!("task schema failed: {}", e))?;
        }
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            hold_expiry_s,
            crash_grace_s,
            heartbeat_expiry_s,
            queue_grace_s,
            fix_round_cap,
        })
    }

    /// Delete the rows matching `where_sql` (a fragment like "WHERE task_id =
    /// ?1", or empty for all), returning the (task, slot) pairs freed first so
    /// callers can clear the scheduler's claims on those slots.
    fn delete_matching(
        &self,
        where_sql: &str,
        args: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<(String, String)>, String> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let select = format!("SELECT task_id, slot_name FROM task_holds {where_sql}");
        let freed: Vec<(String, String)> = conn
            .prepare(&select)
            .map_err(|e| format!("list holds: {e}"))?
            .query_map(args, |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| format!("read holds: {e}"))?
            .filter_map(Result::ok)
            .collect();
        let delete = format!("DELETE FROM task_holds {where_sql}");
        conn.execute(&delete, args)
            .map_err(|e| format!("delete holds: {e}"))?;
        Ok(freed)
    }

    /// Claim or refresh the hold for `task` on `slot`, called when a task
    /// request dispatches. An existing hold keeps its created_at and progress;
    /// the step marker on arrival only moves steps_done forward, and a later
    /// declaration of the step count is accepted without resetting progress.
    pub(crate) fn bind_sync(
        &self,
        task: &str,
        slot: &str,
        model: &str,
        req: &TaskRequest,
    ) -> Result<(), String> {
        let now = epoch_now();
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO task_holds
               (task_id, slot_name, model, owner_pid, owner_host,
                steps_declared, steps_done, rounds, created_at, last_seen)
             VALUES (?1, ?2, ?3, ?4, '', ?5, ?6, 0, ?7, ?7)
             ON CONFLICT(task_id, slot_name) DO UPDATE SET
               model = excluded.model,
               owner_pid = COALESCE(excluded.owner_pid, task_holds.owner_pid),
               steps_declared = COALESCE(task_holds.steps_declared, excluded.steps_declared),
               steps_done = MAX(task_holds.steps_done, excluded.steps_done),
               last_seen = excluded.last_seen",
            params![
                task,
                slot,
                model,
                req.pid.map(i64::from),
                req.steps_declared,
                req.step.unwrap_or(0),
                now,
            ],
        )
        .map_err(|e| format!("bind hold {task}@{slot}: {e}"))?;
        Ok(())
    }

    /// Count one completed request for the task's hold on `slot` (rounds += 1),
    /// then auto-release when the task finished its declared steps or reached
    /// the fix-round cap. Returns the task id when the hold auto-released, so
    /// the caller can clear the scheduler's claim on the slot.
    #[cfg(test)]
    pub(crate) fn finalize_sync(&self, task: &str, slot: &str) -> Result<Option<String>, String> {
        self.finalize_sync_with_cap(task, slot, None)
    }

    /// Same as [`Self::finalize_sync`], allowing a per-model profile `max_rounds`
    /// cap override to replace the global `fix_round_cap` for this request.
    pub(crate) fn finalize_sync_with_cap(
        &self,
        task: &str,
        slot: &str,
        cap_override: Option<i64>,
    ) -> Result<Option<String>, String> {
        let now = epoch_now();
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "UPDATE task_holds SET rounds = rounds + 1, last_seen = ?3
             WHERE task_id = ?1 AND slot_name = ?2",
            params![task, slot, now],
        )
        .map_err(|e| format!("finalize hold {task}@{slot}: {e}"))?;
        let rows: Vec<(Option<i64>, i64, i64)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT steps_declared, steps_done, rounds FROM task_holds
                     WHERE task_id = ?1 AND slot_name = ?2",
                )
                .map_err(|e| format!("read hold {task}@{slot}: {e}"))?;
            let rows = stmt
                .query_map(params![task, slot], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .map_err(|e| format!("read hold {task}@{slot}: {e}"))?;
            rows.filter_map(Result::ok).collect()
        };
        let Some(&(steps_declared, steps_done, rounds)) = rows.first() else {
            return Ok(None); // hold already gone; nothing to release
        };
        let base_cap = cap_override
            .filter(|&n| n > 0)
            .unwrap_or(self.fix_round_cap);
        let effective_cap = steps_declared
            .filter(|&n| n > 0)
            .map_or(base_cap, |n| n.max(base_cap));
        let done =
            steps_declared.is_some_and(|n| n > 0 && steps_done >= n) || rounds >= effective_cap;
        if !done {
            return Ok(None);
        }
        conn.execute(
            "DELETE FROM task_holds WHERE task_id = ?1 AND slot_name = ?2",
            params![task, slot],
        )
        .map_err(|e| format!("auto-release hold {task}@{slot}: {e}"))?;
        Ok(Some(task.to_string()))
    }

    /// Release every hold owned by `task` and return the freed (task, slot)
    /// pairs so the caller can clear the scheduler's claims.
    pub(crate) fn release_sync(&self, task: &str) -> Result<Vec<(String, String)>, String> {
        self.delete_matching("WHERE task_id = ?1", &[&task])
    }

    /// Release `task_or_batch` and any `<task_or_batch>:<subtask>` sibling holds
    /// created by a multi-subtask placement plan or batch.
    pub(crate) fn release_prefix_sync(
        &self,
        task_or_batch: &str,
    ) -> Result<Vec<(String, String)>, String> {
        self.delete_matching(
            "WHERE task_id = ?1 OR substr(task_id, 1, length(?1) + 1) = ?1 || ':'",
            &[&task_or_batch],
        )
    }

    /// Return a read-only snapshot (`slot_name`, `model`, `steps_done`, `rounds`) of `task`'s hold.
    pub(crate) fn held_snapshot_sync(
        &self,
        task: &str,
    ) -> Option<crate::strategy_hybrid::HeldTaskSnapshot> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT slot_name, model, steps_done, rounds
             FROM task_holds WHERE task_id = ?1 ORDER BY created_at LIMIT 1",
            params![task],
            |r| {
                Ok(crate::strategy_hybrid::HeldTaskSnapshot {
                    slot_name: r.get(0)?,
                    model: r.get(1)?,
                    steps_done: r.get(2)?,
                    rounds: r.get(3)?,
                })
            },
        )
        .ok()
    }

    /// The current fix-round count of a task's hold on `slot` (issue #16),
    /// for the live dashboard view. None when the task holds nothing there.
    pub(crate) fn rounds_for(&self, task: &str, slot: &str) -> Option<i64> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT rounds FROM task_holds WHERE task_id = ?1 AND slot_name = ?2",
            params![task, slot],
            |row| row.get(0),
        )
        .ok()
    }

    /// Release every hold (bare `llm-use down`); returns the freed pairs.
    pub(crate) fn release_all_sync(&self) -> Result<Vec<(String, String)>, String> {
        self.delete_matching("", &[])
    }

    /// Refresh last_seen for every hold of `task` (remote heartbeat). Returns
    /// false when the task holds nothing.
    pub(crate) fn heartbeat_sync(&self, task: &str) -> Result<bool, String> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let n = conn
            .execute(
                "UPDATE task_holds SET last_seen = ?2 WHERE task_id = ?1",
                params![task, epoch_now()],
            )
            .map_err(|e| format!("heartbeat {task}: {e}"))?;
        Ok(n > 0)
    }

    /// True when `task` currently holds at least one slot.
    pub(crate) fn has_hold_sync(&self, task: &str) -> Result<bool, String> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM task_holds WHERE task_id = ?1",
                params![task],
                |r| r.get(0),
            )
            .map_err(|e| format!("check hold {task}: {e}"))?;
        Ok(n > 0)
    }

    /// Expire holds whose local owner crashed (past the grace window), remote
    /// holds whose heartbeat went stale, and any hold with no activity past the
    /// safety expiry; prune queue tickets untouched past the queue grace.
    /// Returns the freed (task, slot) pairs and the pruned task ids.
    pub(crate) fn sweep_sync(&self) -> Result<SweepResult, String> {
        let now = epoch_now();
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = SweepResult::default();
        let expired: Vec<(String, String)> = {
            let mut stmt = conn
                .prepare("SELECT task_id, slot_name, owner_pid, last_seen FROM task_holds")
                .map_err(|e| format!("sweep holds: {e}"))?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, f64>(3)?,
                    ))
                })
                .map_err(|e| format!("sweep holds: {e}"))?;
            rows.filter_map(Result::ok)
                .filter(|(_task, _slot, pid, last_seen)| {
                    let idle = now - *last_seen;
                    let crash_expired = match pid {
                        Some(p) => !process_alive(*p as u32) && idle > self.crash_grace_s as f64,
                        None => idle > self.heartbeat_expiry_s as f64,
                    };
                    crash_expired || idle > self.hold_expiry_s as f64
                })
                .map(|(task, slot, _pid, _last_seen)| (task, slot))
                .collect()
        };
        for (task, slot) in &expired {
            conn.execute(
                "DELETE FROM task_holds WHERE task_id = ?1 AND slot_name = ?2",
                params![task, slot],
            )
            .map_err(|e| format!("sweep delete {task}@{slot}: {e}"))?;
        }
        out.freed = expired;
        let cutoff = now - self.queue_grace_s as f64;
        let pruned: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT task_id FROM task_queue WHERE last_seen < ?1")
                .map_err(|e| format!("prune queue: {e}"))?;
            let rows = stmt
                .query_map(params![cutoff], |r| r.get(0))
                .map_err(|e| format!("prune queue: {e}"))?;
            rows.filter_map(Result::ok).collect()
        };
        if !pruned.is_empty() {
            conn.execute(
                "DELETE FROM task_queue WHERE last_seen < ?1",
                params![cutoff],
            )
            .map_err(|e| format!("prune queue: {e}"))?;
            out.pruned = pruned;
        }
        Ok(out)
    }

    /// Record that `task` is blocked waiting for capacity on `model`. The
    /// first enqueue fixes queued_at (its FIFO place); a reconnect within the
    /// grace window keeps its place and only refreshes last_seen.
    pub(crate) fn enqueue_sync(&self, task: &str, model: &str) -> Result<(), String> {
        let now = epoch_now();
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO task_queue (task_id, model, queued_at, last_seen)
             VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(task_id) DO UPDATE SET
               model = excluded.model,
               last_seen = excluded.last_seen",
            params![task, model, now],
        )
        .map_err(|e| format!("enqueue {task}: {e}"))?;
        Ok(())
    }

    /// Remove `task`'s queue ticket once it dispatches or fails.
    pub(crate) fn dequeue_sync(&self, task: &str) -> Result<(), String> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute("DELETE FROM task_queue WHERE task_id = ?1", params![task])
            .map_err(|e| format!("dequeue {task}: {e}"))?;
        Ok(())
    }

    /// Current holds for /admin/queue and the dashboard: task, slot, model,
    /// owner, step and round progress, age, and idle time.
    pub(crate) fn list_holds_sync(&self) -> Result<Vec<Value>, String> {
        let now = epoch_now();
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn
            .prepare(
                "SELECT task_id, slot_name, model, owner_pid, owner_host,
                        steps_declared, steps_done, rounds, created_at, last_seen
                 FROM task_holds ORDER BY task_id, slot_name",
            )
            .map_err(|e| format!("list holds: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(json!({
                    "task": r.get::<_, String>(0)?,
                    "slot": r.get::<_, String>(1)?,
                    "model": r.get::<_, Option<String>>(2)?,
                    "owner_pid": r.get::<_, Option<i64>>(3)?,
                    "owner_host": r.get::<_, String>(4)?,
                    "steps_declared": r.get::<_, Option<i64>>(5)?,
                    "steps_done": r.get::<_, i64>(6)?,
                    "rounds": r.get::<_, i64>(7)?,
                    "created_at": r.get::<_, f64>(8)?,
                    "last_seen": r.get::<_, f64>(9)?,
                }))
            })
            .map_err(|e| format!("list holds: {e}"))?;
        Ok(rows
            .filter_map(Result::ok)
            .map(|mut v| {
                v["age_s"] = json!(now - v["created_at"].as_f64().unwrap_or(now));
                v["idle_s"] = json!(now - v["last_seen"].as_f64().unwrap_or(now));
                v
            })
            .collect())
    }

    /// Queued (blocked) tasks in FIFO order of queued_at.
    pub(crate) fn list_queue_sync(&self) -> Result<Vec<Value>, String> {
        let now = epoch_now();
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn
            .prepare(
                "SELECT task_id, model, queued_at, last_seen
                 FROM task_queue ORDER BY queued_at",
            )
            .map_err(|e| format!("list task queue: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(json!({
                    "task": r.get::<_, String>(0)?,
                    "model": r.get::<_, String>(1)?,
                    "queued_at": r.get::<_, f64>(2)?,
                    "last_seen": r.get::<_, f64>(3)?,
                }))
            })
            .map_err(|e| format!("list task queue: {e}"))?;
        Ok(rows
            .filter_map(Result::ok)
            .map(|mut v| {
                v["wait_s"] = json!(now - v["queued_at"].as_f64().unwrap_or(now));
                v
            })
            .collect())
    }

    /// Holds to restore into the scheduler on startup: every (task, slot)
    /// pair. Holds whose owner crashed stay until the reaper's sweep expires
    /// them, so the slot is not handed to another task in the meantime.
    pub(crate) fn restore_sync(&self) -> Result<Vec<(String, String)>, String> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn
            .prepare("SELECT task_id, slot_name FROM task_holds")
            .map_err(|e| format!("restore holds: {e}"))?;
        let holds = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| format!("restore holds: {e}"))?
            .filter_map(Result::ok)
            .collect();
        Ok(holds)
    }
}

/// Async wrappers around the sync core, following the usage.rs pattern: the
/// connection is locked on a spawn_blocking thread so no await point ever
/// holds it. Sync callers (StreamFinalizer::finalize, startup) call the
/// *_sync methods directly.
impl TaskHolds {
    pub async fn bind(
        &self,
        task: &str,
        slot: &str,
        model: &str,
        req: &TaskRequest,
    ) -> Result<(), String> {
        let me = self.clone();
        let task = task.to_string();
        let slot = slot.to_string();
        let model = model.to_string();
        let req = TaskRequest {
            id: req.id.clone(),
            pid: req.pid,
            steps_declared: req.steps_declared,
            step: req.step,
        };
        tokio::task::spawn_blocking(move || me.bind_sync(&task, &slot, &model, &req))
            .await
            .unwrap_or_else(|e| Err(format!("bind task: {e}")))
    }

    pub async fn finalize(&self, task: &str, slot: &str) -> Result<Option<String>, String> {
        self.finalize_with_cap(task, slot, None).await
    }

    pub async fn finalize_with_cap(
        &self,
        task: &str,
        slot: &str,
        cap_override: Option<i64>,
    ) -> Result<Option<String>, String> {
        let me = self.clone();
        let task = task.to_string();
        let slot = slot.to_string();
        tokio::task::spawn_blocking(move || me.finalize_sync_with_cap(&task, &slot, cap_override))
            .await
            .unwrap_or_else(|e| Err(format!("finalize task: {e}")))
    }

    pub async fn release(&self, task: &str) -> Result<Vec<(String, String)>, String> {
        let me = self.clone();
        let task = task.to_string();
        tokio::task::spawn_blocking(move || me.release_sync(&task))
            .await
            .unwrap_or_else(|e| Err(format!("release task: {e}")))
    }

    pub async fn release_prefix(
        &self,
        task_or_batch: &str,
    ) -> Result<Vec<(String, String)>, String> {
        let me = self.clone();
        let prefix = task_or_batch.to_string();
        tokio::task::spawn_blocking(move || me.release_prefix_sync(&prefix))
            .await
            .unwrap_or_else(|e| Err(format!("release batch holds: {e}")))
    }

    pub async fn release_all(&self) -> Result<Vec<(String, String)>, String> {
        let me = self.clone();
        tokio::task::spawn_blocking(move || me.release_all_sync())
            .await
            .unwrap_or_else(|e| Err(format!("release all tasks: {e}")))
    }

    pub async fn heartbeat(&self, task: &str) -> Result<bool, String> {
        let me = self.clone();
        let task = task.to_string();
        tokio::task::spawn_blocking(move || me.heartbeat_sync(&task))
            .await
            .unwrap_or_else(|e| Err(format!("heartbeat task: {e}")))
    }

    pub async fn has_hold(&self, task: &str) -> Result<bool, String> {
        let me = self.clone();
        let task = task.to_string();
        tokio::task::spawn_blocking(move || me.has_hold_sync(&task))
            .await
            .unwrap_or_else(|e| Err(format!("check task hold: {e}")))
    }

    pub async fn sweep(&self) -> Result<SweepResult, String> {
        let me = self.clone();
        tokio::task::spawn_blocking(move || me.sweep_sync())
            .await
            .unwrap_or_else(|e| Err(format!("sweep task holds: {e}")))
    }

    pub async fn enqueue(&self, task: &str, model: &str) -> Result<(), String> {
        let me = self.clone();
        let task = task.to_string();
        let model = model.to_string();
        tokio::task::spawn_blocking(move || me.enqueue_sync(&task, &model))
            .await
            .unwrap_or_else(|e| Err(format!("enqueue task: {e}")))
    }

    pub async fn dequeue(&self, task: &str) -> Result<(), String> {
        let me = self.clone();
        let task = task.to_string();
        tokio::task::spawn_blocking(move || me.dequeue_sync(&task))
            .await
            .unwrap_or_else(|e| Err(format!("dequeue task: {e}")))
    }

    pub async fn list_holds(&self) -> Result<Vec<Value>, String> {
        let me = self.clone();
        tokio::task::spawn_blocking(move || me.list_holds_sync())
            .await
            .unwrap_or_else(|e| Err(format!("list task holds: {e}")))
    }

    pub async fn list_queue(&self) -> Result<Vec<Value>, String> {
        let me = self.clone();
        tokio::task::spawn_blocking(move || me.list_queue_sync())
            .await
            .unwrap_or_else(|e| Err(format!("list task queue: {e}")))
    }
}

#[cfg(test)]
#[path = "task_holds_tests.rs"]
mod tests;
