# src/locaility/task_holds.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Persistent per-slot task holds and the FIFO task queue (issue #16).

Python parity for gateway/src/task_holds.rs. A request carrying
X-LOCAILITY-Task claims the slot it dispatches to for the whole task: the
claim survives fix rounds, heavy-job unloads, and gateway restarts. It ends
when the task finishes, completes its declared steps, reaches the fix-round
cap, or is released explicitly (llm-use release/down, the admin release
endpoint).

Holds live in the task_holds table and blocked tasks in the task_queue table,
both created by the TASK_TABLE_DDL that usage_db.py owns and applies on every
open, so an existing database picks the tables up as an additive migration.
The connection follows usage_db.py: one sqlite3 connection behind a lock, with
the same pragmas (WAL, busy_timeout 5000) so concurrent callers queue instead
of failing.
"""
import os
import sqlite3
import threading
import time
from dataclasses import dataclass, field
from typing import Dict, List, Optional, Tuple

from .usage_db import PRAGMAS, TASK_TABLE_DDL

# Config defaults for a TaskHolds instance (issue #16), matching the
# task_* keys in gateway/src/config.rs.
HOLD_EXPIRY_S = 7200          # safety expiry with no activity, any hold kind
CRASH_GRACE_S = 300           # grace after a local owner process is gone
HEARTBEAT_EXPIRY_S = 600      # remote holds (no local pid), heartbeat driven
QUEUE_RECONNECT_GRACE_S = 300  # a queued ticket survives this long without reconnect
MAX_FIX_ROUNDS = 5            # fix-round cap: auto-release hands off to cloud review


@dataclass
class TaskHoldConfig:
    """Expiry and cap settings for a TaskHolds instance."""
    hold_expiry_s: int = HOLD_EXPIRY_S
    crash_grace_s: int = CRASH_GRACE_S
    heartbeat_expiry_s: int = HEARTBEAT_EXPIRY_S
    queue_reconnect_grace_s: int = QUEUE_RECONNECT_GRACE_S
    max_fix_rounds: int = MAX_FIX_ROUNDS


@dataclass
class TaskRequest:
    """What one request's task headers declare (extracted once per request).

    `id` is the X-LOCAILITY-Task value; `pid` is the owner's process id,
    recorded for crash detection on local holds; `steps_declared` and `step`
    are the optional X-LOCAILITY-Task-Steps count and the
    X-LOCAILITY-Task-Step progress marker; `host` is the owner's host name."""
    id: str
    pid: Optional[int] = None
    steps_declared: Optional[int] = None
    step: Optional[int] = None
    host: str = ""


@dataclass
class SweepResult:
    """One sweep pass: the (task, slot) holds that expired and the task ids
    whose stale queue tickets were pruned."""
    freed: List[Tuple[str, str]] = field(default_factory=list)
    pruned: List[str] = field(default_factory=list)


def _process_alive(pid: int) -> bool:
    """True when the owning process is still running. The check reads /proc,
    which exists on every platform the gateway targets; a missing entry means
    the process is gone and its hold enters the crash grace window."""
    return os.path.exists("/proc/%d" % pid)


class TaskHolds:
    """Persistent task holds and the FIFO task queue, backed by the
    task_holds and task_queue tables in the locaility database. One SQLite
    connection behind a lock, opened with the usage_db pragmas (WAL,
    busy_timeout 5000)."""

    def __init__(self, db_path: str, config: Optional[TaskHoldConfig] = None):
        self._path = db_path
        self._config = config or TaskHoldConfig()
        self._lock = threading.RLock()
        parent = os.path.dirname(db_path)
        if parent:
            os.makedirs(parent, exist_ok=True)
        self._conn = sqlite3.connect(db_path, timeout=5, check_same_thread=False)
        for pragma in PRAGMAS:
            self._conn.execute(pragma)
        self._conn.executescript(TASK_TABLE_DDL)
        self._conn.commit()

    def close(self):
        with self._lock:
            self._conn.close()

    # -- internals ---------------------------------------------------------

    def _delete_matching(self, where_sql: str, args: tuple) -> List[Tuple[str, str]]:
        """Delete the rows matching `where_sql` (a fragment like
        "WHERE task_id = ?", or empty for all), returning the (task, slot)
        pairs freed first so callers can clear the scheduler's claims on
        those slots."""
        with self._lock:
            freed = self._conn.execute(
                "SELECT task_id, slot_name FROM task_holds " + where_sql, args
            ).fetchall()
            self._conn.execute("DELETE FROM task_holds " + where_sql, args)
            self._conn.commit()
            return [(task, slot) for task, slot in freed]

    # -- holds -------------------------------------------------------------

    def bind(self, req: TaskRequest, slot: str, model: str) -> None:
        """Claim or refresh the hold for `req.id` on `slot`, called when a
        task request dispatches. An existing hold keeps its created_at and
        progress; the step marker on arrival only moves steps_done forward,
        and a later declaration of the step count is accepted without
        resetting progress."""
        now = time.time()
        with self._lock:
            self._conn.execute(
                "INSERT INTO task_holds"
                " (task_id, slot_name, model, owner_pid, owner_host,"
                "  steps_declared, steps_done, rounds, created_at, last_seen)"
                " VALUES (?, ?, ?, ?, ?, ?, ?, 0, ?, ?)"
                " ON CONFLICT(task_id, slot_name) DO UPDATE SET"
                "   model = excluded.model,"
                "   owner_pid = COALESCE(excluded.owner_pid, task_holds.owner_pid),"
                "   steps_declared = COALESCE(task_holds.steps_declared, excluded.steps_declared),"
                "   steps_done = MAX(task_holds.steps_done, excluded.steps_done),"
                "   last_seen = excluded.last_seen",
                (req.id, slot, model, req.pid, req.host, req.steps_declared,
                 req.step or 0, now, now),
            )
            self._conn.commit()

    def finalize(self, task: str, slot: str) -> Optional[str]:
        """Count one completed request for the task's hold on `slot`
        (rounds += 1), then auto-release when the task finished its declared
        steps or reached the fix-round cap. Returns the task id when the hold
        auto-released (the release reason, mirroring the Rust Some(task)), so
        the caller can clear the scheduler's claim on the slot; None when the
        hold stays or is already gone."""
        now = time.time()
        with self._lock:
            self._conn.execute(
                "UPDATE task_holds SET rounds = rounds + 1, last_seen = ?"
                " WHERE task_id = ? AND slot_name = ?",
                (now, task, slot),
            )
            row = self._conn.execute(
                "SELECT steps_declared, steps_done, rounds FROM task_holds"
                " WHERE task_id = ? AND slot_name = ?",
                (task, slot),
            ).fetchone()
            self._conn.commit()
        if row is None:
            return None  # hold already gone; nothing to release
        steps_declared, steps_done, rounds = row
        done = (steps_declared is not None and steps_declared > 0
                and steps_done >= steps_declared) or rounds >= self._config.max_fix_rounds
        if not done:
            return None
        with self._lock:
            self._conn.execute(
                "DELETE FROM task_holds WHERE task_id = ? AND slot_name = ?",
                (task, slot),
            )
            self._conn.commit()
        return task

    def release(self, task: str) -> List[Tuple[str, str]]:
        """Release every hold owned by `task` and return the freed
        (task, slot) pairs so the caller can clear the scheduler's claims."""
        return self._delete_matching("WHERE task_id = ?", (task,))

    def release_all(self) -> List[Tuple[str, str]]:
        """Release every hold (bare `llm-use down`); returns the freed pairs."""
        return self._delete_matching("", ())

    def heartbeat(self, task: str) -> bool:
        """Refresh last_seen for every hold of `task` (remote heartbeat).
        Returns False when the task holds nothing."""
        with self._lock:
            cur = self._conn.execute(
                "UPDATE task_holds SET last_seen = ? WHERE task_id = ?",
                (time.time(), task),
            )
            self._conn.commit()
            return cur.rowcount > 0

    def has_hold(self, task: str) -> bool:
        """True when `task` currently holds at least one slot."""
        with self._lock:
            return self._conn.execute(
                "SELECT COUNT(*) FROM task_holds WHERE task_id = ?", (task,)
            ).fetchone()[0] > 0

    def rounds_for(self, task: str, slot: str) -> Optional[int]:
        """The current fix-round count of a task's hold on `slot` (issue #16),
        for the live dashboard view. None when the task holds nothing there."""
        with self._lock:
            row = self._conn.execute(
                "SELECT rounds FROM task_holds WHERE task_id = ? AND slot_name = ?",
                (task, slot),
            ).fetchone()
            return row[0] if row is not None else None

    def slot_owner(self, slot: str) -> Optional[str]:
        """The task id holding `slot`, or None when the slot is free."""
        with self._lock:
            row = self._conn.execute(
                "SELECT task_id FROM task_holds WHERE slot_name = ?"
                " ORDER BY task_id LIMIT 1",
                (slot,),
            ).fetchone()
            return row[0] if row else None

    def held_slots(self) -> Dict[str, str]:
        """Every held slot mapped to its task id."""
        with self._lock:
            rows = self._conn.execute(
                "SELECT slot_name, task_id FROM task_holds ORDER BY task_id, slot_name"
            ).fetchall()
            return {slot: task for slot, task in rows}

    def restore(self) -> List[Tuple[str, str]]:
        """Holds to restore into the scheduler on startup: every (task, slot)
        pair. Holds whose owner crashed stay until a sweep expires them, so
        the slot is not handed to another task in the meantime."""
        with self._lock:
            return self._conn.execute(
                "SELECT task_id, slot_name FROM task_holds"
            ).fetchall()

    def sweep(self, now: Optional[float] = None) -> SweepResult:
        """Expire holds whose local owner crashed (past the grace window),
        remote holds whose heartbeat went stale, and any hold with no
        activity past the safety expiry; prune queue tickets untouched past
        the queue grace. Returns the freed (task, slot) pairs and the pruned
        task ids. `now` is epoch seconds, defaulting to the current time."""
        now = time.time() if now is None else now
        cfg = self._config
        out = SweepResult()
        with self._lock:
            expired = []
            for task, slot, pid, last_seen in self._conn.execute(
                "SELECT task_id, slot_name, owner_pid, last_seen FROM task_holds"
            ).fetchall():
                idle = now - last_seen
                if pid is not None:
                    crash_expired = not _process_alive(pid) and idle > cfg.crash_grace_s
                else:
                    crash_expired = idle > cfg.heartbeat_expiry_s
                if crash_expired or idle > cfg.hold_expiry_s:
                    expired.append((task, slot))
            for task, slot in expired:
                self._conn.execute(
                    "DELETE FROM task_holds WHERE task_id = ? AND slot_name = ?",
                    (task, slot),
                )
            out.freed = expired
            cutoff = now - cfg.queue_reconnect_grace_s
            pruned = [row[0] for row in self._conn.execute(
                "SELECT task_id FROM task_queue WHERE last_seen < ?", (cutoff,)
            ).fetchall()]
            if pruned:
                self._conn.execute(
                    "DELETE FROM task_queue WHERE last_seen < ?", (cutoff,)
                )
                out.pruned = pruned
            self._conn.commit()
        return out

    # -- queue -------------------------------------------------------------

    def enqueue(self, task: str, model: str) -> None:
        """Record that `task` is blocked waiting for capacity on `model`. The
        first enqueue fixes queued_at (its FIFO place); a reconnect within the
        grace window keeps its place and only refreshes last_seen."""
        now = time.time()
        with self._lock:
            self._conn.execute(
                "INSERT INTO task_queue (task_id, model, queued_at, last_seen)"
                " VALUES (?, ?, ?, ?)"
                " ON CONFLICT(task_id) DO UPDATE SET"
                "   model = excluded.model,"
                "   last_seen = excluded.last_seen",
                (task, model, now, now),
            )
            self._conn.commit()

    def dequeue(self, task: str) -> None:
        """Remove `task`'s queue ticket once it dispatches or fails."""
        with self._lock:
            self._conn.execute("DELETE FROM task_queue WHERE task_id = ?", (task,))
            self._conn.commit()

    # -- listings ----------------------------------------------------------

    def list_holds(self) -> List[dict]:
        """Current holds for the admin queue and the dashboard: task, slot,
        model, owner, step and round progress, age, and idle time. Same JSON
        keys as gateway/src/task_holds.rs list_holds_sync."""
        now = time.time()
        with self._lock:
            rows = self._conn.execute(
                "SELECT task_id, slot_name, model, owner_pid, owner_host,"
                "       steps_declared, steps_done, rounds, created_at, last_seen"
                " FROM task_holds ORDER BY task_id, slot_name"
            ).fetchall()
            return [
                {
                    "task": task,
                    "slot": slot,
                    "model": model,
                    "owner_pid": pid,
                    "owner_host": host,
                    "steps_declared": steps_declared,
                    "steps_done": steps_done,
                    "rounds": rounds,
                    "created_at": created_at,
                    "last_seen": last_seen,
                    "age_s": now - (created_at if created_at is not None else now),
                    "idle_s": now - (last_seen if last_seen is not None else now),
                }
                for task, slot, model, pid, host, steps_declared, steps_done,
                rounds, created_at, last_seen in rows
            ]

    def list_queue(self) -> List[dict]:
        """Queued (blocked) tasks in FIFO order of queued_at. Same JSON keys
        as gateway/src/task_holds.rs list_queue_sync."""
        now = time.time()
        with self._lock:
            rows = self._conn.execute(
                "SELECT task_id, model, queued_at, last_seen"
                " FROM task_queue ORDER BY queued_at"
            ).fetchall()
            return [
                {
                    "task": task,
                    "model": model,
                    "queued_at": queued_at,
                    "last_seen": last_seen,
                    "wait_s": now - (queued_at if queued_at is not None else now),
                }
                for task, model, queued_at, last_seen in rows
            ]