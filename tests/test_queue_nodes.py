# tests/test_queue_nodes.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Multi-node queue attribution parity tests (issue #51).

The Python Scheduler.snapshot_queue reports per-model "nodes" (the nodes
serving the model right now) and "eligible_nodes" (the nodes that could
serve it), and every task hold is attributed to the node its slot lives on.
Mirrors the Rust tests in gateway/src/scheduler_tests.rs and the hold
enrichment in gateway/src/admin.rs queue. In-process only: no sockets, no
subprocesses, no external URLs."""

import os
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

SRC_DIR = str(Path(__file__).resolve().parents[1] / "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from locaility.gateway import Scheduler  # noqa: E402
from locaility.task_holds import (  # noqa: E402
    TaskHoldConfig,
    TaskHolds,
    TaskRequest,
)


def make_scheduler():
    """A Scheduler with slots spread over three remote nodes, the local host,
    and one too-small slot. Models: m (10 GiB) and big (40 GiB, nothing fits).

    slot1/slot2/slot3 fit m; slot4 is local and fits m; slot5 (worker-d) is
    too small to ever be eligible for m."""
    cfg = {
        "models": {
            "m": {"memory_gib": 10},
            "big": {"memory_gib": 40},
        },
        "slots": [
            {"name": "slot1", "node": "worker-a", "memory_gib": 20},
            {"name": "slot2", "node": "worker-b", "memory_gib": 20},
            {"name": "slot3", "node": "worker-c", "memory_gib": 20},
            {"name": "slot4", "memory_gib": 20},
            {"name": "slot5", "node": "worker-d", "memory_gib": 5},
        ],
    }
    return Scheduler(cfg, None, None)


def serve(sched, name, model, state):
    """Pin a slot to a model in a state, as dispatch would."""
    sched.slots[name]["state"] = state
    sched.slots[name]["model"] = model


class QueueNodesTests(unittest.TestCase):
    def setUp(self):
        self.sched = make_scheduler()

    def test_nodes_lists_serving_slots_sorted_and_unique(self):
        # slot1 ready with m, slot2 loading m, on distinct nodes.
        serve(self.sched, "slot1", "m", "ready")
        serve(self.sched, "slot2", "m", "loading")
        m = self.sched.snapshot_queue()["models"]["m"]
        self.assertEqual(m["nodes"], ["worker-a", "worker-b"])

    def test_eligible_nodes_includes_idle_fitting_slots(self):
        serve(self.sched, "slot1", "m", "ready")
        serve(self.sched, "slot2", "m", "loading")
        m = self.sched.snapshot_queue()["models"]["m"]
        # worker-c fits m via idle slot3; slot4 is local and fits; slot5
        # (worker-d, 5 GiB) is too small and never appears.
        self.assertEqual(
            m["eligible_nodes"], ["local", "worker-a", "worker-b", "worker-c"]
        )
        self.assertNotIn("worker-d", m["eligible_nodes"])

    def test_big_model_has_no_eligible_nodes(self):
        # Nothing has 40 GiB, so big is eligible on no node and served nowhere.
        m = self.sched.snapshot_queue()["models"]["big"]
        self.assertEqual(m["nodes"], [])
        self.assertEqual(m["eligible_nodes"], [])

    def test_empty_node_normalized_to_local(self):
        # slot4 is the local slot (no configured node); force an empty label.
        self.sched.slots["slot4"]["node"] = ""
        serve(self.sched, "slot4", "m", "ready")
        m = self.sched.snapshot_queue()["models"]["m"]
        self.assertEqual(m["nodes"], ["local"])
        # slot_node normalizes an empty node and reports local for unknowns.
        self.assertEqual(self.sched.slot_node("slot4"), "local")
        self.assertEqual(self.sched.slot_node("nosuch"), "local")


class HoldNodeTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp(prefix="locaility-queue-nodes-")
        self.addCleanup(shutil.rmtree, self.dir, True)
        self.path = os.path.join(self.dir, "locaility.db")
        self.holds = TaskHolds(self.path, TaskHoldConfig())
        self.sched = make_scheduler()
        self.sched.task_holds = self.holds

    def bind(self, task, slot):
        self.holds.bind(
            TaskRequest(id=task, pid=os.getpid(), steps_declared=None, step=None),
            slot,
            "m",
        )

    def test_holds_attributed_to_slot_node(self):
        self.bind("t1", "slot1")   # worker-a
        self.bind("t2", "nosuch")  # unknown slot -> local
        payload = self.sched.snapshot_queue()
        by_task = {h["task"]: h for h in payload["holds"]}
        self.assertEqual(by_task["t1"]["node"], "worker-a")
        self.assertEqual(by_task["t2"]["node"], "local")
        # The original hold fields are preserved alongside the new node.
        self.assertEqual(by_task["t1"]["slot"], "slot1")
        self.assertEqual(by_task["t1"]["model"], "m")

    def test_local_slot_hold_attributed_to_local(self):
        self.bind("t3", "slot4")  # the local slot
        holds = self.sched.snapshot_queue()["holds"]
        self.assertEqual(holds[0]["node"], "local")

    def test_queue_listing_untouched(self):
        # The task_queue listing keeps its shape; only holds gain a node.
        self.bind("t4", "slot1")
        payload = self.sched.snapshot_queue()
        self.assertIn("task_queue", payload)
        self.assertIsInstance(payload["task_queue"], list)


if __name__ == "__main__":
    unittest.main()