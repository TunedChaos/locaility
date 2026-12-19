# tests/test_task_holds.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Python parity tests for src/locaility/task_holds.py, mirroring the
#[cfg(test)] mod tests in gateway/src/task_holds.rs (issue #16).

Also covers the Python gateway wiring end to end: per-slot task holds,
the persistent task queue, the admin task endpoints, and /admin/queue."""
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

from locaility.task_holds import TaskHoldConfig, TaskHolds, TaskRequest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from fake_backend import FakeBackend  # noqa: E402
from test_gateway_http import REPO_ROOT, SRC_DIR, free_port, http_request  # noqa: E402

# Sweep-test config: short windows so the test can age rows deterministically.
SWEEP_CFG = TaskHoldConfig(hold_expiry_s=60, crash_grace_s=60,
                           heartbeat_expiry_s=60, queue_reconnect_grace_s=60,
                           max_fix_rounds=5)


def temp_db(name):
    """A fresh database path in a scratch directory the caller removes."""
    d = tempfile.mkdtemp(prefix="locaility-taskholds-%s-" % name)
    return d, os.path.join(d, "locaility.db")


def holds(path, config=None):
    return TaskHolds(path, config or TaskHoldConfig())


def req(id, pid=1, steps_declared=None, step=None):
    return TaskRequest(id=id, pid=pid, steps_declared=steps_declared, step=step)


def dead_pid():
    """A pid that is guaranteed gone: spawn and reap a trivial child."""
    try:
        child = subprocess.Popen(["true"])
    except OSError:
        return 2**32 - 1  # u32::MAX fallback, mirroring the Rust test
    pid = child.pid
    child.wait()  # reap it so /proc/<pid> disappears
    return pid


def insert_hold(path, task, slot, pid, last_seen, model="m"):
    """Seed a hold row directly (test helper, like the Rust insert_hold)."""
    conn = sqlite3.connect(path)
    conn.execute(
        "INSERT INTO task_holds"
        " (task_id, slot_name, model, owner_pid, owner_host,"
        "  steps_declared, steps_done, rounds, created_at, last_seen)"
        " VALUES (?, ?, ?, ?, '', NULL, 0, 0, ?, ?)",
        (task, slot, model, pid, last_seen, last_seen),
    )
    conn.commit()
    conn.close()


def set_queue_at(path, task, queued_at):
    conn = sqlite3.connect(path)
    conn.execute("UPDATE task_queue SET queued_at = ? WHERE task_id = ?",
                 (queued_at, task))
    conn.commit()
    conn.close()


class TaskHoldsTests(unittest.TestCase):
    def setUp(self):
        self.dir, self.path = temp_db(self.id().rsplit(".", 1)[-1])
        self.addCleanup(shutil.rmtree, self.dir, True)

    def test_bind_claims_and_rebind_keeps_progress(self):
        h = holds(self.path)
        r = TaskRequest(id="t1", pid=1, steps_declared=3, step=1)
        h.bind(r, "big", "m")
        rows = h.list_holds()
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["steps_declared"], 3)
        self.assertEqual(rows[0]["steps_done"], 1)
        self.assertEqual(rows[0]["rounds"], 0)
        # Rebind with a higher step marker moves progress forward only.
        h.bind(req("t1", step=2), "big", "m")
        self.assertEqual(h.list_holds()[0]["steps_done"], 2)
        # A lower marker never regresses progress.
        h.bind(req("t1", step=1), "big", "m")
        self.assertEqual(h.list_holds()[0]["steps_done"], 2)

    def test_finalize_counts_rounds_and_caps(self):
        h = holds(self.path)  # default max_fix_rounds = 5
        h.bind(req("t1"), "big", "m")
        for _ in range(4):
            self.assertIsNone(h.finalize("t1", "big"))
        self.assertTrue(h.has_hold("t1"))
        # The fifth round hits the cap and auto-releases with the task id.
        self.assertEqual(h.finalize("t1", "big"), "t1")
        self.assertFalse(h.has_hold("t1"))

    def test_finalize_auto_releases_on_declared_steps(self):
        h = holds(self.path)
        h.bind(req("t1", steps_declared=2, step=2), "big", "m")
        self.assertEqual(h.finalize("t1", "big"), "t1")
        self.assertFalse(h.has_hold("t1"))

    def test_hold_without_steps_survives_finalize(self):
        h = holds(self.path)
        h.bind(req("t1"), "big", "m")
        h.finalize("t1", "big")
        self.assertTrue(h.has_hold("t1"))
        # Explicit release frees it and reports the (task, slot) pair.
        self.assertEqual(h.release("t1"), [("t1", "big")])
        self.assertFalse(h.has_hold("t1"))

    def test_release_and_release_all(self):
        h = holds(self.path)
        h.bind(req("t1"), "big", "m")
        h.bind(req("t2"), "small", "m")
        # Explicit release frees just that task's hold and reports the pair.
        self.assertEqual(h.release("t1"), [("t1", "big")])
        self.assertTrue(h.has_hold("t2"))
        # release_all clears everything left and reports the freed pairs.
        freed = h.release_all()
        self.assertEqual(freed, [("t2", "small")])
        self.assertEqual(h.list_holds(), [])

    def test_slot_owner_and_held_slots(self):
        h = holds(self.path)
        h.bind(req("t1"), "big", "m")
        h.bind(req("t2"), "small", "m")
        self.assertEqual(h.slot_owner("big"), "t1")
        self.assertEqual(h.slot_owner("small"), "t2")
        self.assertIsNone(h.slot_owner("free"))
        self.assertEqual(h.held_slots(), {"big": "t1", "small": "t2"})
        h.release("t1")
        self.assertIsNone(h.slot_owner("big"))
        self.assertEqual(h.held_slots(), {"small": "t2"})

    def test_heartbeat_refreshes_or_misses(self):
        h = holds(self.path)
        self.assertFalse(h.heartbeat("nope"))
        h.bind(req("t1"), "big", "m")
        conn = sqlite3.connect(self.path)
        conn.execute("UPDATE task_holds SET last_seen = 1 WHERE task_id = 't1'")
        conn.commit()
        conn.close()
        self.assertTrue(h.heartbeat("t1"))
        idle = h.list_holds()[0]["idle_s"]
        self.assertLess(idle, 5.0, "idle_s after heartbeat: %s" % idle)

    def test_sweep_expires_crashed_remote_and_stale_holds(self):
        h = TaskHolds(self.path, SWEEP_CFG)
        now = time.time()
        # Crash: local pid gone, past the grace window.
        insert_hold(self.path, "crashed", "big", dead_pid(), now - 120.0)
        # Remote: no pid, heartbeat stale.
        insert_hold(self.path, "remote", "big", None, now - 120.0)
        # Safety expiry: owner alive (pid 1) but no activity past hold_expiry_s.
        insert_hold(self.path, "stale", "big", 1, now - 120.0)
        # Fresh crash inside the grace window stays.
        insert_hold(self.path, "fresh-crash", "big", dead_pid(), now - 1.0)
        # Stale queue ticket is pruned.
        conn = sqlite3.connect(self.path)
        conn.execute("INSERT INTO task_queue (task_id, model, queued_at, last_seen)"
                     " VALUES ('q1', 'm', 1, 1)")
        conn.commit()
        conn.close()
        out = h.sweep(now=now)
        freed = sorted(task for task, _ in out.freed)
        self.assertEqual(freed, ["crashed", "remote", "stale"])
        self.assertEqual(out.pruned, ["q1"])
        left = h.list_holds()
        self.assertEqual(len(left), 1)
        self.assertEqual(left[0]["task"], "fresh-crash")
        self.assertEqual(h.list_queue(), [])

    def test_queue_keeps_fifo_place_across_reconnect(self):
        h = holds(self.path)
        h.enqueue("t1", "big")
        h.enqueue("t2", "big")
        set_queue_at(self.path, "t1", 10.0)
        set_queue_at(self.path, "t2", 20.0)
        # t1 reconnects: its FIFO place is kept, only last_seen refreshes.
        h.enqueue("t1", "big")
        rows = h.list_queue()
        self.assertEqual(rows[0]["task"], "t1")
        self.assertEqual(rows[0]["queued_at"], 10.0)
        self.assertEqual(rows[1]["task"], "t2")
        h.dequeue("t1")
        self.assertEqual(len(h.list_queue()), 1)

    def test_holds_survive_reopen(self):
        h = holds(self.path)
        h.bind(req("t1"), "big", "m")
        h.enqueue("t2", "big")
        h.enqueue("t3", "small")
        h.close()
        # A fresh instance (gateway restart) sees the same rows: one active
        # hold and two queued tasks.
        h = holds(self.path)
        self.assertEqual(h.restore(), [("t1", "big")])
        self.assertTrue(h.has_hold("t1"))
        queue = h.list_queue()
        self.assertEqual([row["task"] for row in queue], ["t2", "t3"])


class GatewayTaskHoldTests(unittest.TestCase):
    """Black-box tests: a real gateway process plus the fake backend.

    Covers the issue #16 contract end to end: a task's slot hold survives an
    unload, another task cannot steal the held slot until the hold ends, the
    admin task endpoints work, and /admin/queue lists holds and the task
    queue."""

    def setUp(self):
        self.fake = FakeBackend().start()
        self.addCleanup(self.fake.stop)
        self.tmp = tempfile.mkdtemp(prefix="locaility-taskholds-gw-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.state = os.path.join(self.tmp, "state")
        os.makedirs(self.state)
        self.port = free_port()
        self.base = "http://127.0.0.1:%d" % self.port

    def start_gateway(self, slot_names=("slot1",), queue_timeout_s=20):
        cfg = {
            "runtime": "static",
            "gateway": {"port": self.port, "queue_timeout_s": queue_timeout_s},
            "slots": [
                {"name": name, "role": "general", "memory_gib": 10,
                 "max_concurrency": 1}
                for name in slot_names
            ],
            "models": {
                "alpha": {"memory_gib": 8, "url": self.fake.url,
                          "load_delay_ms": 50},
            },
        }
        self.config = os.path.join(self.tmp, "config.json")
        with open(self.config, "w", encoding="utf-8") as fh:
            json.dump(cfg, fh)
        env = dict(os.environ)
        env["PYTHONPATH"] = SRC_DIR + os.pathsep + env.get("PYTHONPATH", "")
        env["LOCAILITY_STATE"] = self.state
        env.pop("LOCAILITY_ADMIN_TOKEN", None)
        self.proc = subprocess.Popen(
            [sys.executable, "-m", "locaility.gateway",
             "--config", self.config, "--state-dir", self.state],
            cwd=str(REPO_ROOT), env=env,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.addCleanup(self.stop_gateway)
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError("gateway exited early")
            try:
                if http_request(self.base + "/health", timeout=1)[0] == 200:
                    return
            except Exception:
                pass
            time.sleep(0.1)
        raise RuntimeError("gateway did not start")

    def stop_gateway(self):
        self.proc.terminate()
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()

    def chat(self, task_id, steps=None, step=None, timeout=15):
        """One chat completion carrying the task headers; returns the status."""
        headers = {"X-LOCAILITY-Task": task_id}
        if steps is not None:
            headers["X-LOCAILITY-Task-Steps"] = str(steps)
        if step is not None:
            headers["X-LOCAILITY-Task-Step"] = str(step)
        status, _, _ = http_request(
            self.base + "/v1/chat/completions",
            method="POST",
            body={"model": "alpha",
                  "messages": [{"role": "user", "content": "hi"}]},
            headers=headers,
            timeout=timeout,
        )
        return status

    def test_held_slot_blocks_other_task_until_release(self):
        self.start_gateway()
        # Task one takes the slot; its declared steps keep the hold alive
        # past the first completed request.
        self.assertEqual(self.chat("task-one", steps=3, step=1), 200)

        # A heavy-job unload empties the slot but must NOT release the hold.
        status, _, _ = http_request(self.base + "/admin/unload",
                                    method="POST", body={"slot": "slot1"})
        self.assertEqual(status, 200)

        # Task two queues: the held slot is neither dispatched nor reloaded.
        result = {}

        def run_task_two():
            result["status"] = self.chat("task-two", steps=2, timeout=15)

        t = threading.Thread(target=run_task_two)
        t.start()

        # The waiting task shows up in the persistent queue listing while
        # task one still owns the hold.
        holds = queue = []
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            status, _, body = http_request(self.base + "/admin/queue")
            snap = json.loads(body)
            holds = snap.get("holds", [])
            queue = snap.get("task_queue", [])
            if any(row["task"] == "task-two" for row in queue):
                break
            time.sleep(0.1)
        self.assertEqual([row["task"] for row in holds], ["task-one"])
        self.assertEqual([row["task"] for row in queue], ["task-two"])
        # The slot is not stolen even though its model is unloaded.
        t.join(timeout=2)
        self.assertTrue(t.is_alive(), "task two stole the held slot")
        self.assertNotIn("status", result)

        # Releasing task one's hold frees the slot for task two.
        status, _, body = http_request(
            self.base + "/admin/tasks/task-one/release", method="POST")
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body), {"released": 1, "task": "task-one"})

        t.join(timeout=15)
        self.assertFalse(t.is_alive())
        self.assertEqual(result["status"], 200)
        # Both tasks reached the backend.
        self.assertEqual([model for _, model, _ in self.fake.calls],
                         ["alpha", "alpha"])

    def test_heartbeat_release_all_and_queue_listing(self):
        self.start_gateway(slot_names=("slot1", "slot2"))
        # Two tasks hold two slots at once (parallel service, issue #16).
        self.assertEqual(self.chat("task-a", steps=3, step=1), 200)
        self.assertEqual(self.chat("task-b", steps=3, step=1), 200)

        status, _, body = http_request(self.base + "/admin/queue")
        self.assertEqual(status, 200)
        snap = json.loads(body)
        owners = {row["slot"]: row["task"] for row in snap["holds"]}
        self.assertEqual(owners, {"slot1": "task-a", "slot2": "task-b"})
        self.assertEqual(snap["task_queue"], [])

        # Heartbeat refreshes a live hold; an unknown task 404s.
        status, _, body = http_request(
            self.base + "/admin/tasks/task-a/heartbeat", method="POST")
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body), {"ok": True, "task": "task-a"})
        status, _, _ = http_request(
            self.base + "/admin/tasks/ghost/heartbeat", method="POST")
        self.assertEqual(status, 404)

        # release-all ends every hold.
        status, _, body = http_request(
            self.base + "/admin/tasks/release-all", method="POST")
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body), {"released": 2})
        status, _, body = http_request(self.base + "/admin/queue")
        self.assertEqual(json.loads(body)["holds"], [])


if __name__ == "__main__":
    unittest.main()