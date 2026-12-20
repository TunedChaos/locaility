# tests/test_distributed_scheduling.py
"""Scheduler routing behaviour for distributed nodes (issue #1: distribute
load across nodes on separate machines), through the real acquire() path
with a mock controller. Mirrors the scheduler coverage in
gateway/src/sched_nodes_tests.rs and the pin logic in
gateway/src/scheduler.rs.

Covered:
- Weighted dispatch prefers the higher-weight node on equal load; ties break
  by raw in-flight, then node priority, then slot order (single-node
  behaviour stays identical).
- "enabled": false nodes are excluded from placement and dispatch, including
  the node_unavailable fast-fail when a model fits only on them.
- "tag:<tag>" pins match node tags; pin lists use OR semantics.
- replica_policy drives scale-out placement: spread (default), pack,
  prefer_local, and unknown-policy fallback.

Remote-node fixtures use RFC 5737 documentation addresses (never routable).

Run with:  python3 -m unittest tests/test_distributed_scheduling.py -v
"""

import shutil
import sys
import tempfile
import time
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
for _p in (str(REPO_ROOT), str(REPO_ROOT / "src"), str(REPO_ROOT / "tests")):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from distributed_support import DEAD_NODE_URL, _MockController  # noqa: E402

from locaility import gateway  # noqa: E402


class SchedulerRoutingTests(unittest.TestCase):
    """Weighted dispatch, tie-breaks, disabled nodes, tag pins, and replica
    policies through the real acquire() path (mock controller)."""

    def _make_scheduler(self, models_cfg, slot_list=None, nodes=None):
        tmp = tempfile.mkdtemp(prefix="locaility-dist-route-")
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        cfg = {
            "runtime": "static",
            "gateway": {"queue_timeout_s": 2.0, "max_queue": 16},
            "slots": slot_list or [
                {"name": "slot1", "node": "worker-a", "memory_gib": 80.0,
                 "max_concurrency": 1},
                {"name": "slot2", "node": "local", "memory_gib": 80.0,
                 "max_concurrency": 1},
            ],
            "models": models_cfg,
        }
        if nodes is not None:
            cfg["nodes"] = nodes
        return gateway.Scheduler(cfg, _MockController(), gateway.UsageLog(tmp))

    def _ready(self, sched, name, model, in_flight=0):
        """Force a slot into the ready state without a real controller."""
        with sched.cond:
            slot = sched.slots[name]
            slot["state"] = "ready"
            slot["model"] = model
            slot["base_url"] = "http://mock-%s:18766" % name
            slot["in_flight"] = in_flight

    # -- weighted dispatch ---------------------------------------------------

    def test_weighted_dispatch_prefers_higher_weight_node(self):
        sched = self._make_scheduler(
            {"m": {"memory_gib": 40.0}},
            slot_list=[
                {"name": "slot1", "node": "worker-a", "memory_gib": 80.0,
                 "max_concurrency": 4},
                {"name": "slot2", "node": "worker-b", "memory_gib": 80.0,
                 "max_concurrency": 2},
            ],
            nodes={"worker-a": {"url": DEAD_NODE_URL, "weight": 4.0},
                   "worker-b": {"url": "http://192.0.2.11:8100", "weight": 1.0}},
        )
        # slot1: 2 / (4*4) = 0.125, slot2: 1 / (2*1) = 0.5. The heavier node
        # takes the request despite more in-flight work.
        self._ready(sched, "slot1", "m", in_flight=2)
        self._ready(sched, "slot2", "m", in_flight=1)
        slot, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(slot, "slot1")
        sched.release(slot)

    def test_equal_weight_ties_break_by_raw_in_flight(self):
        sched = self._make_scheduler(
            {"m": {"memory_gib": 40.0}},
            slot_list=[
                {"name": "slot1", "node": "worker-a", "memory_gib": 80.0,
                 "max_concurrency": 4},
                {"name": "slot2", "node": "worker-b", "memory_gib": 80.0,
                 "max_concurrency": 2},
            ],
            nodes={"worker-a": {"url": DEAD_NODE_URL},
                   "worker-b": {"url": "http://192.0.2.11:8100"}},
        )
        # Equal weighted ratios (0.5 each); raw in-flight decides: slot2.
        self._ready(sched, "slot1", "m", in_flight=2)
        self._ready(sched, "slot2", "m", in_flight=1)
        slot, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(slot, "slot2")
        sched.release(slot)

    def test_equal_load_ties_break_by_priority(self):
        sched = self._make_scheduler(
            {"m": {"memory_gib": 40.0}},
            slot_list=[
                {"name": "slot1", "node": "worker-a", "memory_gib": 80.0,
                 "max_concurrency": 2},
                {"name": "slot2", "node": "worker-b", "memory_gib": 80.0,
                 "max_concurrency": 2},
            ],
            nodes={"worker-a": {"url": DEAD_NODE_URL, "priority": 5},
                   "worker-b": {"url": "http://192.0.2.11:8100"}},
        )
        self._ready(sched, "slot1", "m", in_flight=1)
        self._ready(sched, "slot2", "m", in_flight=1)
        slot, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(slot, "slot1")  # priority 5 beats 0
        sched.release(slot)

    def test_full_ties_keep_slot_order_single_node_behavior(self):
        sched = self._make_scheduler(
            {"m": {"memory_gib": 40.0}},
            slot_list=[
                {"name": "slot1", "node": "local", "memory_gib": 80.0},
                {"name": "slot2", "node": "local", "memory_gib": 80.0},
            ],
        )
        self._ready(sched, "slot1", "m")
        self._ready(sched, "slot2", "m")
        slot, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(slot, "slot1")  # every key ties: first slot wins
        sched.release(slot)

    # -- disabled nodes ------------------------------------------------------

    def test_disabled_node_excluded_from_placement(self):
        sched = self._make_scheduler(
            {"m": {"memory_gib": 40.0}},
            nodes={"worker-a": {"url": DEAD_NODE_URL, "enabled": False}},
        )
        slot, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(slot, "slot2")
        sched.release(slot)

    def test_model_fitting_only_disabled_node_fails_fast(self):
        sched = self._make_scheduler(
            {"big": {"memory_gib": 90.0}},
            slot_list=[
                {"name": "slot1", "node": "worker-a", "memory_gib": 96.0},
                {"name": "slot2", "node": "local", "memory_gib": 48.0},
            ],
            nodes={"worker-a": {"url": DEAD_NODE_URL, "enabled": False}},
        )
        started = time.monotonic()
        with self.assertRaises(gateway.NodeUnavailable) as ctx:
            sched.acquire("big", 5.0)
        self.assertEqual(ctx.exception.code, "node_unavailable")
        self.assertIn("worker-a", str(ctx.exception))
        self.assertLess(time.monotonic() - started, 1.0)

    def test_disabled_node_ready_slot_not_dispatched(self):
        sched = self._make_scheduler(
            {"m": {"memory_gib": 40.0}},
            slot_list=[
                {"name": "slot1", "node": "worker-a", "memory_gib": 80.0},
                {"name": "slot2", "node": "worker-b", "memory_gib": 80.0},
            ],
            nodes={"worker-a": {"url": DEAD_NODE_URL, "enabled": False},
                   "worker-b": {"url": "http://192.0.2.11:8100"}},
        )
        self._ready(sched, "slot1", "m")
        self._ready(sched, "slot2", "m")
        slot, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(slot, "slot2")
        sched.release(slot)

    def test_sync_node_meta_picks_up_config_change(self):
        sched = self._make_scheduler(
            {"m": {"memory_gib": 40.0}},
            nodes={"worker-a": {"url": DEAD_NODE_URL}},
        )
        self._ready(sched, "slot1", "m")
        self._ready(sched, "slot2", "m")
        # Disable worker-a after the fact and re-sync (what /admin/reload
        # and discovery do): the ready slot on it stops receiving work.
        sched.cfg["nodes"]["worker-a"]["enabled"] = False
        sched.sync_node_meta()
        slot, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(slot, "slot2")
        sched.release(slot)

    # -- tag pins --------------------------------------------------------------

    def test_tag_pin_routes_to_tagged_node(self):
        sched = self._make_scheduler(
            {"m": {"memory_gib": 40.0, "pin": "tag:fast"}},
            nodes={"worker-a": {"url": DEAD_NODE_URL, "tags": ["fast"]},
                   "worker-b": {"url": "http://192.0.2.11:8100", "tags": ["slow"]}},
        )
        slot, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(slot, "slot1")
        sched.release(slot)

    def test_tag_pin_with_no_matching_node_is_too_large(self):
        sched = self._make_scheduler(
            {"m": {"memory_gib": 40.0, "pin": "tag:quantum"}},
            nodes={"worker-a": {"url": DEAD_NODE_URL, "tags": ["fast"]},
                   "worker-b": {"url": "http://192.0.2.11:8100", "tags": ["slow"]}},
        )
        with self.assertRaises(gateway.TooLarge) as ctx:
            sched.acquire("m", 0.5)
        self.assertEqual(ctx.exception.code, "model_too_large")

    def test_pin_list_matches_either_node_or_tag_pin(self):
        # OR semantics (mirrors Rust allowed_by_pin): a slot is allowed when
        # ANY pin matches it. slot1 matches "tag:fast", slot2 matches
        # "node:worker-b", so both are candidates and node priority breaks
        # the tie. Under AND semantics slot2 would be excluded outright.
        sched = self._make_scheduler(
            {"m": {"memory_gib": 40.0, "pin": ["node:worker-b", "tag:fast"]}},
            slot_list=[
                {"name": "slot1", "node": "worker-a", "memory_gib": 80.0},
                {"name": "slot2", "node": "worker-b", "memory_gib": 80.0},
            ],
            nodes={"worker-a": {"url": DEAD_NODE_URL, "tags": ["fast"]},
                   "worker-b": {"url": "http://192.0.2.11:8100", "priority": 5}},
        )
        self._ready(sched, "slot1", "m")
        self._ready(sched, "slot2", "m")
        slot, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(slot, "slot2")  # node pin honored; tag pin also allowed
        sched.release(slot)

    # -- replica placement policies -------------------------------------------

    def _scale_out_scheduler(self, policy, models=None):
        model = dict(models or {})
        model.update({"memory_gib": 40.0, "max_replicas": 2})
        if policy is not None:
            model["replica_policy"] = policy
        sched = self._make_scheduler(
            {"m": model},
            slot_list=[
                {"name": "slot1", "node": "worker-a", "memory_gib": 80.0},
                {"name": "slot2", "node": "worker-b", "memory_gib": 80.0},
                {"name": "slot3", "node": "worker-a", "memory_gib": 80.0},
            ],
        )
        return sched

    def test_spread_policy_places_second_replica_on_other_node(self):
        sched = self._scale_out_scheduler(None)  # default: spread
        first, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(first, "slot1")
        second, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(second, "slot2")  # worker-b has no replica yet
        sched.release(first)
        sched.release(second)

    def test_pack_policy_places_second_replica_on_replica_node(self):
        sched = self._scale_out_scheduler("pack")
        first, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(first, "slot1")
        second, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(second, "slot3")  # same node as the first replica
        sched.release(first)
        sched.release(second)

    def test_prefer_local_policy_prefers_local_node(self):
        sched = self._make_scheduler(
            {"m": {"memory_gib": 40.0, "replica_policy": "prefer_local"}},
            slot_list=[
                {"name": "slot1", "node": "worker-a", "memory_gib": 80.0},
                {"name": "slot2", "node": "local", "memory_gib": 80.0},
            ],
        )
        slot, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(slot, "slot2")
        sched.release(slot)

    def test_unknown_policy_falls_back_to_spread(self):
        sched = self._scale_out_scheduler("bogus")
        first, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(first, "slot1")
        second, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(second, "slot2")
        sched.release(first)
        sched.release(second)


if __name__ == "__main__":
    unittest.main()
