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
    pub(crate) fn finalize_sync(&self, task: &str, slot: &str) -> Result<Option<String>, String> {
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
        let done = steps_declared.is_some_and(|n| n > 0 && steps_done >= n)
            || rounds >= self.fix_round_cap;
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
        let me = self.clone();
        let task = task.to_string();
        let slot = slot.to_string();
        tokio::task::spawn_blocking(move || me.finalize_sync(&task, &slot))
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
mod tests {
    use super::*;

    fn temp_db(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("locaility-gateway-taskholds-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("locaility.db")
    }

    fn holds(path: &std::path::Path) -> TaskHolds {
        TaskHolds::new(path, 3600, 60, 60, 60, 5).unwrap()
    }

    fn req(id: &str) -> TaskRequest {
        TaskRequest {
            id: id.to_string(),
            pid: Some(1),
            steps_declared: None,
            step: None,
        }
    }

    /// A pid that is guaranteed gone: spawn and reap a trivial child.
    fn dead_pid() -> u32 {
        let Ok(mut child) = std::process::Command::new("true").spawn() else {
            return u32::MAX;
        };
        let pid = child.id();
        let _ = child.wait(); // reap it so /proc/<pid> disappears
        pid
    }

    fn insert_hold(h: &TaskHolds, task: &str, slot: &str, pid: Option<i64>, last_seen: f64) {
        let conn = h.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO task_holds
               (task_id, slot_name, model, owner_pid, owner_host,
                steps_declared, steps_done, rounds, created_at, last_seen)
             VALUES (?1, ?2, 'm', ?3, '', NULL, 0, 0, ?4, ?4)",
            params![task, slot, pid, last_seen],
        )
        .unwrap();
    }

    #[test]
    fn bind_claims_and_rebind_keeps_progress() {
        let path = temp_db("bind");
        let h = holds(&path);
        let r = TaskRequest {
            id: "t1".into(),
            pid: Some(1),
            steps_declared: Some(3),
            step: Some(1),
        };
        h.bind_sync("t1", "big", "m", &r).unwrap();
        let holds = h.list_holds_sync().unwrap();
        assert_eq!(holds.len(), 1);
        assert_eq!(holds[0]["steps_declared"], 3);
        assert_eq!(holds[0]["steps_done"], 1);
        assert_eq!(holds[0]["rounds"], 0);
        // Rebind with a higher step marker moves progress forward only.
        let r2 = TaskRequest {
            step: Some(2),
            ..req("t1")
        };
        h.bind_sync("t1", "big", "m", &r2).unwrap();
        let holds = h.list_holds_sync().unwrap();
        assert_eq!(holds[0]["steps_done"], 2);
        // A lower marker never regresses progress.
        let r3 = TaskRequest {
            step: Some(1),
            ..req("t1")
        };
        h.bind_sync("t1", "big", "m", &r3).unwrap();
        assert_eq!(h.list_holds_sync().unwrap()[0]["steps_done"], 2);
    }

    #[test]
    fn finalize_counts_rounds_and_caps() {
        let path = temp_db("rounds");
        let h = holds(&path); // fix_round_cap = 5
        h.bind_sync("t1", "big", "m", &req("t1")).unwrap();
        for _ in 0..4 {
            assert_eq!(h.finalize_sync("t1", "big").unwrap(), None);
        }
        assert!(h.has_hold_sync("t1").unwrap());
        // The fifth round hits the cap and auto-releases.
        assert_eq!(h.finalize_sync("t1", "big").unwrap().as_deref(), Some("t1"));
        assert!(!h.has_hold_sync("t1").unwrap());
    }

    #[test]
    fn finalize_auto_releases_on_declared_steps() {
        let path = temp_db("steps");
        let h = holds(&path);
        let r = TaskRequest {
            steps_declared: Some(2),
            step: Some(2),
            ..req("t1")
        };
        h.bind_sync("t1", "big", "m", &r).unwrap();
        assert_eq!(h.finalize_sync("t1", "big").unwrap().as_deref(), Some("t1"));
        assert!(!h.has_hold_sync("t1").unwrap());
    }

    #[test]
    fn hold_without_steps_survives_finalize() {
        let path = temp_db("nosteps");
        let h = holds(&path);
        h.bind_sync("t1", "big", "m", &req("t1")).unwrap();
        h.finalize_sync("t1", "big").unwrap();
        assert!(h.has_hold_sync("t1").unwrap());
        // Explicit release frees it and reports the slot.
        assert_eq!(
            h.release_sync("t1").unwrap(),
            vec![("t1".to_string(), "big".to_string())]
        );
        assert!(!h.has_hold_sync("t1").unwrap());
    }

    #[test]
    fn release_all_clears_every_task() {
        let path = temp_db("releaseall");
        let h = holds(&path);
        h.bind_sync("t1", "big", "m", &req("t1")).unwrap();
        h.bind_sync("t2", "small", "m", &req("t2")).unwrap();
        let freed = h.release_all_sync().unwrap();
        assert_eq!(freed.len(), 2);
        assert!(h.list_holds_sync().unwrap().is_empty());
    }

    #[test]
    fn heartbeat_refreshes_or_misses() {
        let path = temp_db("heartbeat");
        let h = holds(&path);
        assert!(!h.heartbeat_sync("nope").unwrap());
        h.bind_sync("t1", "big", "m", &req("t1")).unwrap();
        let conn = h.conn.lock().unwrap();
        conn.execute(
            "UPDATE task_holds SET last_seen = 1 WHERE task_id = 't1'",
            [],
        )
        .unwrap();
        drop(conn);
        assert!(h.heartbeat_sync("t1").unwrap());
        let idle = h.list_holds_sync().unwrap()[0]["idle_s"].as_f64().unwrap();
        assert!(idle < 5.0, "idle_s after heartbeat: {idle}");
    }

    #[test]
    fn sweep_expires_crashed_remote_and_stale_holds() {
        let path = temp_db("sweep");
        let h = TaskHolds::new(&path, 60, 60, 60, 60, 5).unwrap();
        let now = epoch_now();
        // Crash: local pid gone, past the grace window.
        insert_hold(&h, "crashed", "big", Some(dead_pid() as i64), now - 120.0);
        // Remote: no pid, heartbeat stale.
        insert_hold(&h, "remote", "big", None, now - 120.0);
        // Safety expiry: owner alive but no activity past hold_expiry_s.
        insert_hold(&h, "stale", "big", Some(1), now - 120.0);
        // Fresh crash inside the grace window stays.
        insert_hold(&h, "fresh-crash", "big", Some(dead_pid() as i64), now - 1.0);
        // Stale queue ticket is pruned.
        {
            let conn = h.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO task_queue (task_id, model, queued_at, last_seen)
                 VALUES ('q1', 'm', 1, 1)",
                [],
            )
            .unwrap();
        }
        let out = h.sweep_sync().unwrap();
        let mut freed: Vec<String> = out.freed.iter().map(|(t, _)| t.clone()).collect();
        freed.sort();
        assert_eq!(freed, vec!["crashed", "remote", "stale"]);
        assert_eq!(out.pruned, vec!["q1".to_string()]);
        let left = h.list_holds_sync().unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0]["task"], "fresh-crash");
        assert!(h.list_queue_sync().unwrap().is_empty());
    }

    #[test]
    fn queue_keeps_fifo_place_across_reconnect() {
        let path = temp_db("queue");
        let h = holds(&path);
        h.enqueue_sync("t1", "big").unwrap();
        h.enqueue_sync("t2", "big").unwrap();
        let conn = h.conn.lock().unwrap();
        conn.execute(
            "UPDATE task_queue SET queued_at = 10 WHERE task_id = 't1'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE task_queue SET queued_at = 20 WHERE task_id = 't2'",
            [],
        )
        .unwrap();
        drop(conn);
        // t1 reconnects: place is kept, only last_seen refreshes.
        h.enqueue_sync("t1", "big").unwrap();
        let rows = h.list_queue_sync().unwrap();
        assert_eq!(rows[0]["task"], "t1");
        assert_eq!(rows[0]["queued_at"], json!(10.0));
        assert_eq!(rows[1]["task"], "t2");
        h.dequeue_sync("t1").unwrap();
        assert_eq!(h.list_queue_sync().unwrap().len(), 1);
    }

    #[test]
    fn holds_survive_reopen() {
        let path = temp_db("reopen");
        {
            let h = holds(&path);
            h.bind_sync("t1", "big", "m", &req("t1")).unwrap();
            h.enqueue_sync("t2", "big").unwrap();
        }
        // A fresh instance (gateway restart) sees the same rows.
        let h = holds(&path);
        assert_eq!(
            h.restore_sync().unwrap(),
            vec![("t1".to_string(), "big".to_string())]
        );
        assert!(h.has_hold_sync("t1").unwrap());
        assert_eq!(h.list_queue_sync().unwrap().len(), 1);
    }
}
