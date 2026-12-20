# tests/test_node_failover.py
"""Node health monitoring and mid-request failover tests (issue #2).

Three layers, mirroring gateway/src/node_health_tests.rs plus the
black-box coverage docs/distributed.md section 7 promises:

1. In-process NodeHealth unit tests: probe threshold down and recovery,
   immediate marking, snapshot shape, config sync and pruning.
2. In-process Scheduler and proxy-helper tests against a mock controller:
   down-node placement rules, the node_unavailable fast-fail, and the
   failover helper semantics (usage rows, slot cleanup, no cascade).
3. Live-gateway HTTP tests against fake worker backends (probe-driven
   /admin/nodes transitions, the X-LOCAILITY-Failover header on a
   pre-header failover, mid-stream dropout reported as an SSE error
   event, and the dashboard WebSocket nodes snapshot key) live in
   tests/test_node_failover_live.py, which starts a real gateway
   subprocess.

Remote-node fixtures use RFC 5737 documentation addresses (192.0.2.x);
local test backends use 127.0.0.1.

Run with:  python3 -m unittest tests/test_node_failover.py -v
"""

import json
import os
import shutil
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from types import SimpleNamespace

REPO_ROOT = Path(__file__).resolve().parents[1]
SRC_DIR = str(REPO_ROOT / "src")
for _p in (str(REPO_ROOT), SRC_DIR, str(REPO_ROOT / "tests")):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from tests.fake_backend import FakeBackend  # noqa: E402

from locaility import gateway, live, node_health, usage_db  # noqa: E402

# RFC 5737 documentation addresses: never routable, so a node url pointing
# here always fails its health probes (a dead node fixture).
DEAD_NODE_URL = "http://192.0.2.1:9"


class _MockController:
    """Mirrors tests/test_distributed.py's _MockController: every model
    loads into every slot and the backend url is per-slot (unreachable on
    purpose; placement tests never send traffic)."""

    def __init__(self):
        self.loads = []
        self.unloads = []

    def load(self, model_name, slot):
        self.loads.append((model_name, slot))
        return "http://mock-%s:18766" % slot

    def unload(self, model_name, slot):
        self.unloads.append((model_name, slot))

    def api_model(self, model_name):
        return model_name


class _UrlController:
    """Controller whose load() returns one fixed backend url, so failover
    resends in the proxy-helper tests hit the in-process fake backend."""

    def __init__(self, url):
        self.url = url
        self.loads = []

    def load(self, model_name, slot):
        self.loads.append((model_name, slot))
        return self.url

    def unload(self, model_name, slot):
        pass

    def api_model(self, model_name):
        return model_name


def _make_record(slot=None, model="m", status=None, outcome=None):
    """A usage record shaped like the proxy's in-flight record. ts is a real
    timestamp because the usage table requires it NOT NULL (the proxy fills it
    at request start, and usage_db.record's setdefault will not replace None).
    """
    return {
        "ts": gateway.utc_now_iso(),
        "kind": "local",
        "agent": None,
        "tag": None,
        "model": model,
        "slot": slot,
        "endpoint": "/v1/chat/completions",
        "status": status,
        "prompt_tokens": None,
        "completion_tokens": None,
        "cached_prompt_tokens": None,
        "queue_ms": None,
        "latency_ms": None,
        "stream": False,
        "task_id": None,
    }


class _DyingResponse:
    """A backend response whose body read fails like a dead connection."""

    def __init__(self):
        self.reads = 0

    def read(self):
        self.reads += 1
        raise ConnectionResetError(104, "Connection reset by peer")

    def close(self):
        pass


class NodeHealthUnitTests(unittest.TestCase):
    """In-process NodeHealth: thresholds, transitions, snapshots, sync."""

    def test_threshold_down_then_recovery(self):
        health = node_health.NodeHealth()
        self.assertFalse(health.is_node_down("worker-a"))
        # threshold 2: the first failure alone does not mark the node down
        self.assertFalse(health.record_probe_failure("worker-a", "refused", 2))
        self.assertFalse(health.is_node_down("worker-a"))
        # the second consecutive failure crosses the threshold
        self.assertTrue(health.record_probe_failure("worker-a", "refused", 2))
        self.assertTrue(health.is_node_down("worker-a"))
        # further failures do not re-report the transition
        self.assertFalse(health.record_probe_failure("worker-a", "refused", 2))
        # one success recovers the node and reports the transition
        self.assertTrue(health.record_probe_ok("worker-a"))
        self.assertFalse(health.is_node_down("worker-a"))
        # further successes do not re-report it
        self.assertFalse(health.record_probe_ok("worker-a"))

    def test_threshold_below_one_is_immediate(self):
        health = node_health.NodeHealth()
        self.assertTrue(health.record_probe_failure("worker-a", "refused", 0))
        self.assertTrue(health.is_node_down("worker-a"))

    def test_failure_counter_resets_after_success(self):
        health = node_health.NodeHealth()
        health.record_probe_failure("worker-a", "refused", 2)
        health.record_probe_ok("worker-a")
        # the counter restarted: one more failure is below the threshold
        self.assertFalse(health.record_probe_failure("worker-a", "refused", 2))
        self.assertFalse(health.is_node_down("worker-a"))

    def test_mark_node_down_now_is_immediate_and_idempotent(self):
        health = node_health.NodeHealth()
        self.assertTrue(health.mark_node_down_now("worker-a", "transport failure"))
        self.assertTrue(health.is_node_down("worker-a"))
        # already down: no second transition report, the count still grows
        self.assertFalse(health.mark_node_down_now("worker-a", "transport failure"))
        entry = health.snapshot([])[0]
        self.assertEqual(entry["consecutive_failures"], 2)
        self.assertEqual(entry["last_error"], "transport failure")

    def test_snapshot_shape_and_slots(self):
        health = node_health.NodeHealth()
        health.ensure_node("worker-a", DEAD_NODE_URL)
        health.mark_node_down_now("worker-a", "transport failure")
        snap = health.snapshot([
            ("slot2", "worker-a"),
            ("slot1", "local"),
            ("slot3", "worker-a"),
        ])
        self.assertEqual(len(snap), 1)
        entry = snap[0]
        self.assertEqual(entry["name"], "worker-a")
        self.assertEqual(entry["url"], DEAD_NODE_URL)
        self.assertEqual(entry["state"], "down")
        self.assertEqual(entry["slots"], ["slot2", "slot3"])
        self.assertTrue(entry["down_since"])
        self.assertEqual(entry["last_error"], "transport failure")
        for key in ("consecutive_failures", "last_ok_at", "last_checked_at"):
            self.assertIn(key, entry)
        # local slots are not attached to a remote node entry
        self.assertNotIn("slot1", entry["slots"])

    def test_snapshot_sorted_by_name(self):
        health = node_health.NodeHealth()
        health.ensure_node("worker-b", "http://192.0.2.2:9")
        health.ensure_node("worker-a", DEAD_NODE_URL)
        names = [entry["name"] for entry in health.snapshot([])]
        self.assertEqual(names, ["worker-a", "worker-b"])

    def test_healthy_state_after_recovery(self):
        health = node_health.NodeHealth()
        health.ensure_node("worker-a", DEAD_NODE_URL)
        health.record_probe_failure("worker-a", "refused", 1)
        health.record_probe_ok("worker-a")
        entry = health.snapshot([])[0]
        self.assertEqual(entry["state"], "healthy")
        self.assertEqual(entry["consecutive_failures"], 0)
        self.assertIsNone(entry["last_error"])
        self.assertIsNone(entry["down_since"])
        self.assertTrue(entry["last_ok_at"])

    def test_empty_snapshot(self):
        self.assertEqual(node_health.NodeHealth().snapshot([]), [])

    def test_sync_config_registers_remote_and_skips_local(self):
        health = node_health.NodeHealth()
        cfg = {"nodes": {
            "worker-a": {"url": DEAD_NODE_URL},
            "local": {"url": "http://127.0.0.1:9"},
        }}
        health.sync_config(cfg)
        names = [entry["name"] for entry in health.snapshot([])]
        self.assertEqual(names, ["worker-a"])  # local is never registered

    def test_sync_config_prunes_removed_nodes(self):
        health = node_health.NodeHealth()
        health.ensure_node("gone", "http://192.0.2.9:9")
        health.sync_config({"nodes": {"worker-a": {"url": DEAD_NODE_URL}}})
        names = [entry["name"] for entry in health.snapshot([])]
        self.assertEqual(names, ["worker-a"])

    def test_ensure_node_keeps_existing_history(self):
        health = node_health.NodeHealth()
        health.mark_node_down_now("worker-a", "transport failure")
        health.ensure_node("worker-a", "http://198.51.100.7:9")
        entry = health.snapshot([])[0]
        self.assertEqual(entry["state"], "down")  # history survives re-ensure

class SchedulerFailoverTests(unittest.TestCase):
    """In-process scheduler placement rules for down nodes and excludes,
    mirroring gateway/src/node_health_tests.rs's scheduler cases."""

    def _make_scheduler(self, models_cfg, slot_list=None):
        tmp = tempfile.mkdtemp(prefix="locaility-sched-failover-")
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
        usage = gateway.UsageLog(tmp)
        return gateway.Scheduler(cfg, _MockController(), usage)

    def test_down_node_slots_are_not_placed(self):
        sched = self._make_scheduler({"m": {"memory_gib": 40.0}})
        sched.mark_node_down("worker-a")
        slot, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(slot, "slot2")  # the healthy sibling takes the work
        sched.release(slot)

    def test_mark_node_down_empties_idle_slots(self):
        sched = self._make_scheduler({"m": {"memory_gib": 40.0}})
        slot, _, _ = sched.acquire("m", 1.0)
        self.assertEqual(slot, "slot1")
        sched.release(slot)  # slot1 ready with m loaded, in_flight 0
        sched.mark_node_down("worker-a")
        with sched.cond:
            slot1 = sched.slots["slot1"]
            self.assertEqual(slot1["state"], "empty")
            self.assertIsNone(slot1["model"])
            self.assertIsNone(slot1["base_url"])

    def test_mark_node_down_keeps_inflight_slots_until_release(self):
        sched = self._make_scheduler(
            {"m": {"memory_gib": 40.0, "max_concurrency": 2}})
        slot, _, _ = sched.acquire("m", 1.0)  # slot1, in_flight 1
        sched.mark_node_down("worker-a")
        with sched.cond:
            self.assertEqual(sched.slots["slot1"]["state"], "ready")
            self.assertEqual(sched.slots["slot1"]["in_flight"], 1)
        sched.release(slot)
        with sched.cond:
            self.assertEqual(sched.slots["slot1"]["state"], "empty")

    def test_mark_node_up_makes_slots_placeable_again(self):
        sched = self._make_scheduler(
            {"big": {"memory_gib": 90.0}},
            slot_list=[
                {"name": "slot1", "node": "worker-a", "memory_gib": 96.0},
                {"name": "slot2", "node": "local", "memory_gib": 48.0},
            ],
        )
        sched.mark_node_down("worker-a")
        with self.assertRaises(gateway.NodeUnavailable):
            sched.acquire("big", 0.5)
        sched.mark_node_up("worker-a")
        slot, _, _ = sched.acquire("big", 1.0)
        self.assertEqual(slot, "slot1")
        sched.release(slot)

    def test_model_fitting_only_a_down_node_fails_fast(self):
        sched = self._make_scheduler(
            {"big": {"memory_gib": 90.0}},
            slot_list=[
                {"name": "slot1", "node": "worker-a", "memory_gib": 96.0},
                {"name": "slot2", "node": "local", "memory_gib": 48.0},
            ],
        )
        sched.mark_node_down("worker-a")
        started = time.monotonic()
        with self.assertRaises(gateway.NodeUnavailable) as ctx:
            sched.acquire("big", 5.0)
        elapsed = time.monotonic() - started
        self.assertEqual(ctx.exception.status, 503)
        self.assertEqual(ctx.exception.code, "node_unavailable")
        self.assertIn("worker-a", str(ctx.exception))
        # immediate: far below the 5s queue timeout it would hit if it queued
        self.assertLess(elapsed, 1.0)

    def test_model_fitting_only_a_healthy_node_is_placed(self):
        sched = self._make_scheduler(
            {"big": {"memory_gib": 90.0}},
            slot_list=[
                {"name": "slot1", "node": "worker-a", "memory_gib": 96.0},
                {"name": "slot2", "node": "local", "memory_gib": 48.0},
            ],
        )
        slot, _, _ = sched.acquire("big", 1.0)
        self.assertEqual(slot, "slot1")
        sched.release(slot)

    def test_too_large_model_still_raises_too_large(self):
        sched = self._make_scheduler(
            {"huge": {"memory_gib": 999.0}},
            slot_list=[
                {"name": "slot1", "node": "worker-a", "memory_gib": 96.0},
            ],
        )
        sched.mark_node_down("worker-a")
        with self.assertRaises(gateway.TooLarge) as ctx:
            sched.acquire("huge", 0.5)
        self.assertEqual(ctx.exception.code, "model_too_large")

    def test_exclude_skips_named_slots(self):
        sched = self._make_scheduler({"m": {"memory_gib": 40.0}})
        slot, _, _ = sched.acquire("m", 1.0, exclude=["slot1"])
        self.assertEqual(slot, "slot2")
        sched.release(slot)

    def test_invalidate_slot_errors_busy_then_empties_on_release(self):
        sched = self._make_scheduler({"m": {"memory_gib": 40.0}})
        slot, _, _ = sched.acquire("m", 1.0)  # slot1 ready, in_flight 1
        sched.invalidate_slot("slot1")
        with sched.cond:
            self.assertEqual(sched.slots["slot1"]["state"], "error")
        sched.release(slot)
        with sched.cond:
            self.assertEqual(sched.slots["slot1"]["state"], "empty")
            self.assertIsNone(sched.slots["slot1"]["model"])

    def test_invalidate_idle_slot_clears_model(self):
        sched = self._make_scheduler({"m": {"memory_gib": 40.0}})
        slot, _, _ = sched.acquire("m", 1.0)
        sched.release(slot)
        sched.invalidate_slot("slot1")
        with sched.cond:
            self.assertEqual(sched.slots["slot1"]["state"], "empty")
            self.assertIsNone(sched.slots["slot1"]["model"])
            self.assertIsNone(sched.slots["slot1"]["base_url"])

    def test_health_slot_pairs(self):
        sched = self._make_scheduler({"m": {"memory_gib": 40.0}})
        pairs = dict(sched.health_slot_pairs())
        self.assertEqual(pairs, {"slot1": "worker-a", "slot2": "local"})

    def test_slot_node_defaults_to_local(self):
        sched = self._make_scheduler({"m": {"memory_gib": 40.0}})
        self.assertEqual(sched.slot_node("slot1"), "worker-a")
        self.assertEqual(sched.slot_node("slot2"), "local")
        self.assertEqual(sched.slot_node("missing"), "local")

    def test_excluded_slot_blocked_while_inflight_queues_then_times_out(self):
        # Issue #2: with the only fitting slot occupied and explicitly
        # excluded (a failover retry), the request queues and times out
        # instead of being placed on the excluded slot.
        sched = self._make_scheduler(
            {"m": {"memory_gib": 40.0}},
            slot_list=[
                {"name": "slot1", "node": "worker-a", "memory_gib": 80.0,
                 "max_concurrency": 1},
            ],
        )
        slot1, _, _ = sched.acquire("m", 1.0)  # slot1 in flight, full
        start = time.monotonic()
        with self.assertRaises(gateway.QueueTimeout):
            sched.acquire("m", 0.3, exclude=["slot1"])
        self.assertGreaterEqual(time.monotonic() - start, 0.25)
        sched.release(slot1)


class ProxyHelperTests(unittest.TestCase):
    """In-process tests for the node_health proxy helpers: the failover
    gate, usage-row bookkeeping, slot cleanup, and the no-cascade rule."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-proxy-failover-")
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.usage = gateway.UsageLog(self.tmp)
        self.live = live.LiveTracker()
        self.node_health = node_health.NodeHealth()

    def _cfg(self, nodes=None, slots=None, models=None):
        return {
            "gateway": {"queue_timeout_s": 2.0, "max_queue": 16},
            "nodes": ({"worker-a": {"url": DEAD_NODE_URL}}
                      if nodes is None else nodes),
            "slots": slots if slots is not None else [
                {"name": "slot1", "node": "worker-a", "memory_gib": 80.0},
                {"name": "slot2", "node": "local", "memory_gib": 80.0},
            ],
            "models": models if models is not None else {"m": {"memory_gib": 40.0}},
        }

    def _server(self, cfg=None, controller=None):
        cfg = self._cfg() if cfg is None else cfg
        controller = _MockController() if controller is None else controller
        sched = gateway.Scheduler(cfg, controller, self.usage)
        return SimpleNamespace(scheduler=sched, usage=self.usage, live=self.live,
                               cfg=cfg, node_health=self.node_health)

    def _rows(self):
        return usage_db.rows(state_dir=self.tmp)

    def test_failover_applies_gate(self):
        server = self._server()
        # the implicit local node never fails over
        self.assertFalse(node_health.failover_applies(server, "slot2"))
        # an unknown slot defaults to local, so it never fails over either
        self.assertFalse(node_health.failover_applies(server, "missing"))
        # a configured remote node does
        self.assertTrue(node_health.failover_applies(server, "slot1"))

    def test_failover_applies_unconfigured_node_false(self):
        cfg = self._cfg(
            nodes={},  # worker-a is referenced by a slot but not configured
            slots=[{"name": "slot1", "node": "worker-a", "memory_gib": 80.0}],
        )
        server = self._server(cfg)
        self.assertFalse(node_health.failover_applies(server, "slot1"))

    def test_record_failed_attempt_stamps_and_records(self):
        server = self._server()
        record = _make_record(slot="slot1")
        started = time.monotonic() - 0.05
        node_health.record_failed_attempt(server, record, started)
        self.assertEqual(record["status"], 502)
        self.assertEqual(record["outcome"], "backend_error")
        self.assertGreaterEqual(record["latency_ms"], 0)
        rows = self._rows()
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["status"], 502)
        self.assertEqual(rows[0]["outcome"], "backend_error")

    def test_reset_record_clears_retry_fields(self):
        record = _make_record(slot="slot1", status=502, outcome="backend_error")
        record["latency_ms"] = 12
        record["queue_ms"] = 5
        node_health.reset_record(record)
        for key in ("status", "outcome", "latency_ms", "slot", "queue_ms"):
            self.assertIsNone(record[key], key)

    def test_stream_error_event_shape(self):
        event = node_health.stream_error_event("boom")
        self.assertTrue(event.startswith("data: "))
        self.assertTrue(event.endswith("\n\n"))
        payload = json.loads(event[len("data: "):].strip())
        self.assertEqual(payload["error"]["message"], "boom")
        self.assertEqual(payload["error"]["type"], "server_error")
        self.assertEqual(payload["error"]["code"], "node_unavailable")

    def test_failover_headers_value(self):
        self.assertEqual(
            node_health.failover_headers("slot1", "slot2"),
            {"X-LOCAILITY-Failover": "slot1->slot2"},
        )

    def test_rewrite_body_model(self):
        body = {"model": "m", "messages": []}
        raw = json.dumps(body).encode("utf-8")
        # same name (or no api_model): the original bytes are returned as-is
        self.assertIs(node_health.rewrite_body_model(raw, body, "m", "m"), raw)
        self.assertIs(node_health.rewrite_body_model(raw, body, None, "m"), raw)
        # a different serving name rewrites the body's model field
        raw2 = node_health.rewrite_body_model(raw, body, "served-name", "m")
        self.assertEqual(json.loads(raw2)["model"], "served-name")

    def test_mid_stream_failure_local_keeps_reference_behavior(self):
        server = self._server()
        record = _make_record(slot="slot2", status=200)
        started = time.monotonic() - 0.05
        reported = node_health.mid_stream_failure(server, record, started, "slot2")
        self.assertFalse(reported)  # local: no SSE error event
        self.assertEqual(record["status"], 200)  # header-time status untouched
        self.assertIsNone(record["latency_ms"])
        self.assertEqual(self._rows(), [])  # nothing recorded here
        self.assertFalse(self.node_health.is_node_down("local"))

    def test_mid_stream_failure_remote_reports_and_marks_down(self):
        server = self._server()
        record = _make_record(slot="slot1", status=200)
        started = time.monotonic() - 0.05
        reported = node_health.mid_stream_failure(server, record, started, "slot1")
        self.assertTrue(reported)
        self.assertEqual(record["status"], 200)  # client already holds 200
        self.assertGreaterEqual(record["latency_ms"], 0)
        self.assertTrue(self.node_health.is_node_down("worker-a"))
        rows = self._rows()
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["status"], 200)
        with server.scheduler.cond:
            self.assertEqual(server.scheduler.slots["slot1"]["state"], "empty")

    def test_fail_send_records_releases_and_resets(self):
        server = self._server()
        record = _make_record(slot="slot1")
        started = time.monotonic() - 0.05
        node_health.fail_send(server, record, started, "slot1")
        # the failed attempt is its own 502 usage row
        rows = self._rows()
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["status"], 502)
        # the record is reset for the retry
        for key in ("status", "outcome", "latency_ms", "slot", "queue_ms"):
            self.assertIsNone(record[key], key)
        # the node is marked down and the slot invalidated
        self.assertTrue(self.node_health.is_node_down("worker-a"))
        with server.scheduler.cond:
            self.assertEqual(server.scheduler.slots["slot1"]["state"], "empty")

    def test_failover_retry_places_healthy_sibling(self):
        server = self._server()
        record = _make_record()
        body = {"model": "m", "messages": []}
        raw = json.dumps(body).encode("utf-8")
        slot, base_url, raw_out = node_health.failover_retry(
            server, record, None, "m", body, raw, exclude=["slot2"])
        self.assertEqual(slot, "slot1")  # slot2 excluded, slot1 takes the work
        self.assertEqual(record["slot"], "slot1")
        self.assertIsNotNone(record["queue_ms"])
        self.assertEqual(raw_out, raw)  # api_model == model: no rewrite

    def test_failover_retry_records_acquire_error_and_reraises(self):
        cfg = self._cfg(
            slots=[
                {"name": "slot1", "node": "worker-a", "memory_gib": 96.0},
                {"name": "slot2", "node": "local", "memory_gib": 48.0},
            ],
            models={"big": {"memory_gib": 90.0}},
        )
        server = self._server(cfg)
        server.scheduler.mark_node_down("worker-a")
        record = _make_record()
        body = {"model": "big", "messages": []}
        raw = json.dumps(body).encode("utf-8")
        with self.assertRaises(gateway.NodeUnavailable):
            node_health.failover_retry(server, record, None, "big", body, raw,
                                       exclude=[])
        self.assertEqual(record["status"], 503)
        self.assertEqual(record["outcome"], "node_unavailable")
        rows = self._rows()
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["status"], 503)

    def test_failover_resend_success_stamps_retry(self):
        fake = FakeBackend().start()
        self.addCleanup(fake.stop)
        server = self._server(self._cfg(), _UrlController(fake.url))
        record = _make_record(slot="slot1")
        body = {"model": "m", "messages": [{"role": "user", "content": "hi"}]}
        raw = json.dumps(body).encode("utf-8")
        headers = {"Content-Type": "application/json",
                   "Content-Length": str(len(raw))}
        conn, resp, base_url, raw_out = node_health.failover_resend(
            server, record, None, "m", body, raw, headers,
            base_url=fake.url, path="/v1/chat/completions", stream=False,
            failed_slot="slot1", started=time.monotonic() - 0.05)
        try:
            self.assertEqual(resp.status, 200)
        finally:
            conn.close()
        # only the failed attempt is recorded here; the caller records the
        # retry's outcome after reading the body
        rows = self._rows()
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["status"], 502)
        # the record now follows the retry's outcome and slot
        self.assertEqual(record["status"], 200)
        self.assertEqual(record["outcome"], "ok")
        self.assertEqual(record["slot"], "slot2")
        # worker-a is down, slot1 invalidated, Content-Length refreshed
        self.assertTrue(self.node_health.is_node_down("worker-a"))
        with server.scheduler.cond:
            self.assertEqual(server.scheduler.slots["slot1"]["state"], "empty")
        self.assertEqual(headers["Content-Length"], str(len(raw_out)))

    def test_failover_resend_retry_send_failure_no_cascade(self):
        # both slots sit on remote nodes whose backend is unreachable: the
        # first send fails and worker-a goes down, the retry on worker-b
        # fails too, and the plain 502 path runs without cascading worker-b
        # down (no cascade)
        dead = FakeBackend().start()
        dead.stop()  # free the port so connecting to it is refused
        dead_url = dead.url
        cfg = self._cfg(
            nodes={
                "worker-a": {"url": DEAD_NODE_URL},
                "worker-b": {"url": DEAD_NODE_URL},
            },
            slots=[
                {"name": "slot1", "node": "worker-a", "memory_gib": 80.0},
                {"name": "slot2", "node": "worker-b", "memory_gib": 80.0},
            ],
        )
        server = self._server(cfg, _UrlController(dead_url))
        record = _make_record(slot="slot1")
        body = {"model": "m", "messages": [{"role": "user", "content": "hi"}]}
        raw = json.dumps(body).encode("utf-8")
        headers = {"Content-Type": "application/json",
                   "Content-Length": str(len(raw))}
        with self.assertRaises(gateway.LoadFailed):
            node_health.failover_resend(
                server, record, None, "m", body, raw, headers,
                base_url=dead_url, path="/v1/chat/completions", stream=False,
                failed_slot="slot1", started=time.monotonic() - 0.05)
        # the record's slot is cleared and both attempts are recorded
        self.assertIsNone(record["slot"])
        self.assertEqual(len(self._rows()), 2)
        # the failed node is down, but the retry's node is untouched
        self.assertTrue(self.node_health.is_node_down("worker-a"))
        self.assertFalse(self.node_health.is_node_down("worker-b"))


class NodeHealthLoopThreadTests(unittest.TestCase):
    def test_stop_event_does_not_shadow_thread_stop(self):
        # Python 3.9's Thread.join() calls self._stop(); storing an Event on
        # self._stop raises TypeError: 'Event' object is not callable.
        health = node_health.NodeHealth()
        loop = node_health.NodeHealthLoop(
            config_path=None,
            cfg_getter=lambda: {"gateway": {"node_health_interval_s": 0}},
            scheduler=None,
            health=health,
        )
        self.assertIsInstance(loop.stop_event, threading.Event)
        self.assertNotIsInstance(getattr(loop, "_stop", None), threading.Event)
        self.assertTrue(callable(getattr(loop, "_stop", lambda: None)))
        loop.start()
        loop.stop()
        loop.join(timeout=5)
        self.assertFalse(loop.is_alive())
