# tests/test_distributed_routing.py
"""Distributed routing unit tests (issue #1: distribute load across nodes on
separate machines), the Python parity half of Pass A.

Layers covered here (the acquire() scheduler behaviour lives in
tests/test_distributed_scheduling.py and the live gateway layer in
tests/test_distributed_routing_live.py), mirroring the Rust coverage in
gateway/src/node_discovery.rs and gateway/src/sched_nodes_tests.rs:

1. Discovery parsing: parse_node_entry / parse_node_entries (both document
   forms), load_file_nodes, parse_env_nodes, discover_from_config, and
   merge_nodes with static-wins collision handling.
2. Routing helpers: sched_nodes effective_weight, node_routing_map,
   sync_node_meta (disabled nodes), node_admin_fields, node_tags,
   load_ratio, dispatch_rank, node_has_replica, and replica_rank for the
   spread / pack / prefer_local policies.
3. Probe and refresh: probe_seeds drives mark_node_up / mark_node_down on
   health transitions; discover_into merges into the live config and records
   added names; DiscoveryRefreshLoop is a daemon thread whose stop() ends it
   and which logs broken sources without dying.

The GET /admin/nodes node-view payload contract (issue #33) lives in
tests/test_admin_nodes_payload.py, kept separate to stay under the line
limit.

Remote-node fixtures use RFC 5737 documentation addresses or stopped
fake backends (instant connection refusal).

Run with:  python3 -m unittest tests/test_distributed_routing.py -v
"""

import contextlib
import io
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
for _p in (str(REPO_ROOT), str(REPO_ROOT / "src"), str(REPO_ROOT / "tests")):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from distributed_support import (  # noqa: E402
    DEAD_NODE_URL,
    FakeBackend,
    _FakeServer,
    _MockController,
    _RecordingScheduler,
)

from locaility import node_discovery, node_health, sched_nodes  # noqa: E402


class ParseNodeEntryTests(unittest.TestCase):
    """parse_node_entry fills every NodeConfig default and rejects bad
    input with the bare inner message (callers add the node-name prefix)."""

    def test_minimal_entry_gets_all_defaults(self):
        entry = node_discovery.parse_node_entry("worker-a", {"url": "http://192.0.2.10:8100"})
        self.assertEqual(entry["name"], "worker-a")
        self.assertEqual(entry["url"], "http://192.0.2.10:8100")
        self.assertEqual(entry["token_env"], "LOCAILITY_NODE_TOKEN")
        self.assertEqual(entry["timeout_s"], 900.0)
        self.assertIsNone(entry["node_id"])
        self.assertFalse(entry["allow_plaintext"])
        self.assertIsNone(entry["ca_cert"])
        self.assertIsNone(entry["signing_key_env"])
        self.assertEqual(entry["tags"], [])
        self.assertEqual(entry["weight"], 1.0)
        self.assertEqual(entry["priority"], 0)
        self.assertTrue(entry["enabled"])

    def test_full_entry_keeps_every_field_and_strips_url(self):
        entry = node_discovery.parse_node_entry("worker-b", {
            "url": "https://198.51.100.7:8443/",
            "token_env": "MY_TOKEN",
            "timeout_s": 42.5,
            "node_id": "node-7",
            "allow_plaintext": True,
            "ca_cert": "/etc/locaility/ca.pem",
            "signing_key_env": "MY_SIGNING_KEY",
            "tags": ["fast", "gpu"],
            "weight": 3.0,
            "priority": 5,
            "enabled": False,
        })
        self.assertEqual(entry["url"], "https://198.51.100.7:8443")
        self.assertEqual(entry["token_env"], "MY_TOKEN")
        self.assertEqual(entry["timeout_s"], 42.5)
        self.assertEqual(entry["node_id"], "node-7")
        self.assertTrue(entry["allow_plaintext"])
        self.assertEqual(entry["ca_cert"], "/etc/locaility/ca.pem")
        self.assertEqual(entry["signing_key_env"], "MY_SIGNING_KEY")
        self.assertEqual(entry["tags"], ["fast", "gpu"])
        self.assertEqual(entry["weight"], 3.0)
        self.assertEqual(entry["priority"], 5)
        self.assertFalse(entry["enabled"])

    def test_numeric_strings_are_coerced(self):
        entry = node_discovery.parse_node_entry("worker-c", {
            "url": DEAD_NODE_URL, "timeout_s": "12", "weight": "2.5"})
        self.assertEqual(entry["timeout_s"], 12.0)
        self.assertEqual(entry["weight"], 2.5)

    def test_missing_url_is_rejected(self):
        with self.assertRaises(ValueError) as ctx:
            node_discovery.parse_node_entry("worker-a", {"tags": []})
        self.assertIn('missing required field "url"', str(ctx.exception))

    def test_empty_url_is_rejected(self):
        with self.assertRaises(ValueError) as ctx:
            node_discovery.parse_node_entry("worker-a", {"url": "   "})
        self.assertIn('"url" must be a non-empty string', str(ctx.exception))

    def test_non_object_entry_is_rejected(self):
        with self.assertRaises(ValueError) as ctx:
            node_discovery.parse_node_entry("worker-a", "http://192.0.2.10")
        self.assertEqual(str(ctx.exception), "entry must be an object")

    def test_bad_types_are_rejected(self):
        for field, value, needle in [
            ("tags", "fast", '"tags" must be an array of strings'),
            ("tags", [1], '"tags" must be an array of strings'),
            ("priority", 1.5, '"priority" must be an integer'),
            ("priority", True, '"priority" must be an integer'),
            ("enabled", "yes", '"enabled" must be a boolean'),
            ("allow_plaintext", 1, '"allow_plaintext" must be a boolean'),
            ("timeout_s", "soon", '"timeout_s" must be a number'),
            ("weight", [2], '"weight" must be a number'),
            ("url", 5, '"url" must be a string'),
        ]:
            with self.subTest(field=field):
                with self.assertRaises(ValueError) as ctx:
                    node_discovery.parse_node_entry(
                        "worker-a", {"url": DEAD_NODE_URL, field: value})
                self.assertIn(needle, str(ctx.exception))

class ParseNodeEntriesTests(unittest.TestCase):
    """Both accepted document forms, with the Rust error strings."""

    def test_object_form(self):
        nodes = node_discovery.parse_node_entries({"nodes": {
            "worker-b": {"url": "http://192.0.2.11:8100"},
            "worker-a": {"url": "http://192.0.2.10:8100"},
        }})
        self.assertEqual(sorted(nodes), ["worker-a", "worker-b"])
        self.assertEqual(nodes["worker-a"]["url"], "http://192.0.2.10:8100")

    def test_array_form(self):
        nodes = node_discovery.parse_node_entries([
            {"name": "worker-a", "url": "http://192.0.2.10:8100", "weight": 2},
            {"name": "worker-b", "url": "http://192.0.2.11:8100"},
        ])
        self.assertEqual(sorted(nodes), ["worker-a", "worker-b"])
        self.assertEqual(nodes["worker-a"]["weight"], 2.0)

    def test_array_entry_missing_name_is_rejected(self):
        with self.assertRaises(ValueError) as ctx:
            node_discovery.parse_node_entries([{"url": DEAD_NODE_URL}])
        self.assertIn('discovery entry 0 is missing "name"', str(ctx.exception))

    def test_array_entry_non_object_is_rejected(self):
        with self.assertRaises(ValueError) as ctx:
            node_discovery.parse_node_entries(["nope"])
        self.assertIn("discovery entry 0 must be an object", str(ctx.exception))

    def test_nodes_key_must_be_object(self):
        with self.assertRaises(ValueError) as ctx:
            node_discovery.parse_node_entries({"nodes": []})
        self.assertIn('discovery "nodes" must be an object', str(ctx.exception))

    def test_entry_errors_are_prefixed_with_node_name(self):
        with self.assertRaises(ValueError) as ctx:
            node_discovery.parse_node_entries({"nodes": {"worker-z": {"tags": []}}})
        self.assertIn("node 'worker-z':", str(ctx.exception))

    def test_other_documents_are_rejected(self):
        for document in ("text", 5, None):
            with self.subTest(document=document):
                with self.assertRaises(ValueError) as ctx:
                    node_discovery.parse_node_entries(document)
                self.assertIn(
                    'discovery document must be {"nodes": {...}} or an array',
                    str(ctx.exception))


class FileAndEnvSourceTests(unittest.TestCase):
    """load_file_nodes, parse_env_nodes, and discover_from_config."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-dist-src-")
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)

    def _write(self, text, name="nodes.json"):
        path = os.path.join(self.tmp, name)
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(text)
        return path

    def test_load_file_nodes_reads_and_parses(self):
        path = self._write(json.dumps({"nodes": {
            "worker-a": {"url": DEAD_NODE_URL}}}))
        nodes = node_discovery.load_file_nodes(path)
        self.assertEqual(list(nodes), ["worker-a"])

    def test_load_file_missing_file(self):
        missing = os.path.join(self.tmp, "nope.json")
        with self.assertRaises(ValueError) as ctx:
            node_discovery.load_file_nodes(missing)
        self.assertIn("cannot read discovery file", str(ctx.exception))

    def test_load_file_invalid_json(self):
        path = self._write("{not json")
        with self.assertRaises(ValueError) as ctx:
            node_discovery.load_file_nodes(path)
        self.assertIn("is not valid JSON", str(ctx.exception))

    def test_parse_env_nodes_reads_json_env_var(self):
        var = "LOCAILITY_TEST_DISCOVERY_%d" % os.getpid()
        os.environ[var] = json.dumps([
            {"name": "worker-a", "url": DEAD_NODE_URL}])
        self.addCleanup(os.environ.pop, var, None)
        nodes = node_discovery.parse_env_nodes(var)
        self.assertEqual(list(nodes), ["worker-a"])

    def test_parse_env_nodes_unset_var(self):
        with self.assertRaises(ValueError) as ctx:
            node_discovery.parse_env_nodes("LOCAILITY_TEST_UNSET_%d" % os.getpid())
        self.assertIn("is not set", str(ctx.exception))

    def test_parse_env_nodes_invalid_json(self):
        var = "LOCAILITY_TEST_DISCOVERY_BAD"
        os.environ[var] = "{oops"
        self.addCleanup(os.environ.pop, var, None)
        with self.assertRaises(ValueError) as ctx:
            node_discovery.parse_env_nodes(var)
        self.assertIn("is not valid JSON", str(ctx.exception))

    def test_discover_from_config_static_is_empty(self):
        self.assertEqual(node_discovery.discover_from_config({}), {})
        self.assertEqual(
            node_discovery.discover_from_config({"discovery": {"mode": "static"}}), {})

    def test_discover_from_config_file_mode(self):
        path = self._write(json.dumps({"nodes": {
            "worker-a": {"url": DEAD_NODE_URL}}}))
        nodes = node_discovery.discover_from_config(
            {"discovery": {"mode": "file", "file": path}})
        self.assertEqual(list(nodes), ["worker-a"])

    def test_discover_from_config_env_mode(self):
        var = "LOCAILITY_TEST_DISCOVERY_ENV"
        os.environ[var] = json.dumps({"nodes": {
            "worker-a": {"url": DEAD_NODE_URL}}})
        self.addCleanup(os.environ.pop, var, None)
        nodes = node_discovery.discover_from_config(
            {"discovery": {"mode": "env", "env_var": var}})
        self.assertEqual(list(nodes), ["worker-a"])

    def test_discover_from_config_missing_source(self):
        with self.assertRaises(ValueError) as ctx:
            node_discovery.discover_from_config({"discovery": {"mode": "file"}})
        self.assertIn('discovery.file is unset', str(ctx.exception))
        with self.assertRaises(ValueError) as ctx:
            node_discovery.discover_from_config({"discovery": {"mode": "env"}})
        self.assertIn('discovery.env_var is unset', str(ctx.exception))

    def test_discover_from_config_unknown_mode(self):
        with self.assertRaises(ValueError) as ctx:
            node_discovery.discover_from_config(
                {"discovery": {"mode": "magic"}})
        self.assertIn('unknown discovery.mode "magic"', str(ctx.exception))


class MergeNodesTests(unittest.TestCase):
    """Static entries win on name collision; names come back sorted."""

    def test_static_wins_over_discovered(self):
        static = {"worker-a": {"url": "http://192.0.2.10:8100", "weight": 9.0}}
        discovered = {"worker-a": {"url": "http://192.0.2.99:8100"},
                      "worker-b": {"url": "http://192.0.2.11:8100"}}
        merged, added, overridden = node_discovery.merge_nodes(static, discovered)
        self.assertEqual(added, ["worker-b"])
        self.assertEqual(overridden, ["worker-a"])
        self.assertEqual(merged["worker-a"]["url"], "http://192.0.2.10:8100")
        self.assertEqual(merged["worker-a"]["weight"], 9.0)
        self.assertEqual(merged["worker-b"]["url"], "http://192.0.2.11:8100")
        # The static map is never mutated.
        self.assertEqual(list(static), ["worker-a"])

    def test_sorted_name_order(self):
        static = {"zeta": {"url": DEAD_NODE_URL}}
        discovered = {"alpha": {"url": DEAD_NODE_URL},
                      "mid": {"url": DEAD_NODE_URL},
                      "omega": {"url": DEAD_NODE_URL}}
        merged, added, overridden = node_discovery.merge_nodes(static, discovered)
        self.assertEqual(added, ["alpha", "mid", "omega"])
        self.assertEqual(overridden, [])
        self.assertEqual(list(merged), ["alpha", "mid", "omega", "zeta"])


class SchedNodesHelperTests(unittest.TestCase):
    """Unit coverage for the routing helpers in src/locaility/sched_nodes.py."""

    def test_effective_weight(self):
        self.assertEqual(sched_nodes.effective_weight(4), 4.0)
        self.assertEqual(sched_nodes.effective_weight(2.5), 2.5)
        self.assertEqual(sched_nodes.effective_weight(0), 1.0)
        self.assertEqual(sched_nodes.effective_weight(-3), 1.0)
        self.assertEqual(sched_nodes.effective_weight(True), 1.0)
        self.assertEqual(sched_nodes.effective_weight("4"), 1.0)
        self.assertEqual(sched_nodes.effective_weight(None), 1.0)

    def test_node_routing_map_defaults_and_tolerates_garbage(self):
        routing = sched_nodes.node_routing_map({
            "worker-a": {"url": DEAD_NODE_URL, "weight": 3, "priority": 2},
            "worker-b": {"url": DEAD_NODE_URL},
            "broken": "not-a-dict",
        })
        self.assertEqual(routing["worker-a"], {"weight": 3.0, "priority": 2})
        self.assertEqual(routing["worker-b"], {"weight": 1.0, "priority": 0})
        self.assertNotIn("broken", routing)

    def test_sync_node_meta_disabled_set(self):
        routing, disabled = sched_nodes.sync_node_meta({"nodes": {
            "worker-a": {"url": DEAD_NODE_URL, "enabled": False},
            "worker-b": {"url": DEAD_NODE_URL},
            "worker-c": {"url": DEAD_NODE_URL, "enabled": "no"},
            "broken": 5,
        }})
        self.assertEqual(disabled, {"worker-a"})  # non-bool enabled stays enabled
        self.assertIn("worker-b", routing)
        self.assertNotIn("broken", routing)

    def test_sync_node_meta_empty_config(self):
        routing, disabled = sched_nodes.sync_node_meta({})
        self.assertEqual(routing, {})
        self.assertEqual(disabled, set())

    def test_node_tags(self):
        nodes_cfg = {"worker-a": {"url": DEAD_NODE_URL,
                                  "tags": ["fast", 2, "gpu"]}}
        self.assertEqual(sched_nodes.node_tags(nodes_cfg, "worker-a"),
                         ["fast", "gpu"])
        self.assertEqual(sched_nodes.node_tags(nodes_cfg, "worker-b"), [])
        self.assertEqual(sched_nodes.node_tags(nodes_cfg, "broken"), [])
        self.assertEqual(sched_nodes.node_tags(None, "worker-a"), [])

    def test_node_admin_fields(self):
        fields = sched_nodes.node_admin_fields({
            "worker-a": {"url": DEAD_NODE_URL, "tags": ["fast"], "weight": 3.0,
                         "priority": 5, "enabled": False}}, "worker-a")
        self.assertEqual(fields, {"tags": ["fast"], "weight": 3.0,
                                  "priority": 5, "enabled": False})
        defaults = sched_nodes.node_admin_fields(
            {"worker-b": {"url": DEAD_NODE_URL}}, "worker-b")
        self.assertEqual(defaults, {"tags": [], "weight": 1.0,
                                    "priority": 0, "enabled": True})
        self.assertEqual(sched_nodes.node_admin_fields({}, "worker-z"), {})

    def test_load_ratio_and_unknown_node_neutral_weight(self):
        slots = [{"node": "worker-a", "in_flight": 3},
                 {"node": "worker-a", "in_flight": 1},
                 {"node": "worker-b", "in_flight": 2},
                 {"node": "worker-z", "in_flight": 2}]
        routing = {"worker-a": {"weight": 2.0, "priority": 0}}
        self.assertEqual(sched_nodes.load_ratio(routing, slots, "worker-a"), 2.0)
        # Unknown node: neutral weight 1.0, so its ratio is its raw load.
        self.assertEqual(sched_nodes.load_ratio(routing, slots, "worker-z"), 2.0)
        self.assertEqual(sched_nodes.node_load(slots, "worker-b"), 2.0)

    def test_dispatch_rank_weighted_ratio_then_priority(self):
        plain = {"worker-a": {"weight": 4.0, "priority": 0},
                 "worker-b": {"weight": 1.0, "priority": 0}}
        heavy = {"node": "worker-a", "in_flight": 2, "max_concurrency": 2}
        light = {"node": "worker-b", "in_flight": 1, "max_concurrency": 2}
        # 2 / (2*4) = 0.25 beats 1 / (2*1) = 0.5 despite more in flight.
        self.assertLess(sched_nodes.dispatch_rank(plain, heavy),
                        sched_nodes.dispatch_rank(plain, light))
        # Equal weighted ratios (0.25 each): higher priority wins the tie.
        # Raw in-flight is not part of dispatch_rank; it is the caller's
        # later tie-breaker in _try_dispatch's sort key.
        ranked = {"worker-a": {"weight": 2.0, "priority": 5},
                  "worker-b": {"weight": 1.0, "priority": 0}}
        tie_a = {"node": "worker-a", "in_flight": 1, "max_concurrency": 2}
        tie_b = {"node": "worker-b", "in_flight": 1, "max_concurrency": 4}
        self.assertLess(sched_nodes.dispatch_rank(ranked, tie_a),
                        sched_nodes.dispatch_rank(ranked, tie_b))

    def test_dispatch_rank_unknown_node_is_neutral(self):
        rank = sched_nodes.dispatch_rank({}, {"node": "ghost", "in_flight": 0,
                                              "max_concurrency": 2})
        self.assertEqual(rank, (0.0, 0))

    def test_node_has_replica(self):
        slots = [
            {"node": "worker-a", "model": "m", "state": "ready"},
            {"node": "worker-b", "model": "other", "state": "ready"},
            {"node": "worker-b", "model": "m", "state": "loading"},
            {"node": "worker-b", "model": "m", "state": "empty"},
        ]
        self.assertTrue(sched_nodes.node_has_replica(slots, "m", "worker-a"))
        self.assertTrue(sched_nodes.node_has_replica(slots, "m", "worker-b"))
        self.assertFalse(sched_nodes.node_has_replica(slots, "m", "worker-z"))

    def test_replica_rank_spread_prefers_nodes_without_replica(self):
        slots = [{"node": "worker-a", "model": "m", "state": "ready",
                  "in_flight": 0, "memory_gib": 80.0}]
        routing = {}
        lonely = {"node": "worker-b", "state": "empty", "memory_gib": 80.0}
        crowded = {"node": "worker-a", "state": "empty", "memory_gib": 80.0}
        self.assertLess(sched_nodes.replica_rank(routing, slots, "spread", "m", lonely),
                        sched_nodes.replica_rank(routing, slots, "spread", "m", crowded))

    def test_replica_rank_pack_prefers_replica_node(self):
        slots = [{"node": "worker-a", "model": "m", "state": "ready",
                  "in_flight": 0, "memory_gib": 80.0}]
        routing = {}
        lonely = {"node": "worker-b", "state": "empty", "memory_gib": 80.0}
        crowded = {"node": "worker-a", "state": "empty", "memory_gib": 80.0}
        self.assertLess(sched_nodes.replica_rank(routing, slots, "pack", "m", crowded),
                        sched_nodes.replica_rank(routing, slots, "pack", "m", lonely))

    def test_replica_rank_prefer_local(self):
        slots = [{"node": "worker-a", "model": "m", "state": "ready",
                  "in_flight": 0, "memory_gib": 80.0}]
        routing = {}
        local = {"node": "local", "state": "empty", "memory_gib": 80.0}
        remote = {"node": "worker-b", "state": "empty", "memory_gib": 80.0}
        self.assertLess(
            sched_nodes.replica_rank(routing, slots, "prefer_local", "m", local),
            sched_nodes.replica_rank(routing, slots, "prefer_local", "m", remote))

    def test_replica_rank_unknown_policy_falls_back_to_spread(self):
        slots = [{"node": "worker-a", "model": "m", "state": "ready",
                  "in_flight": 0, "memory_gib": 80.0}]
        routing = {}
        lonely = {"node": "worker-b", "state": "empty", "memory_gib": 80.0}
        crowded = {"node": "worker-a", "state": "empty", "memory_gib": 80.0}
        self.assertLess(
            sched_nodes.replica_rank(routing, slots, "bogus", "m", lonely),
            sched_nodes.replica_rank(routing, slots, "bogus", "m", crowded))

    def test_replica_rank_load_then_memory_tiebreaks(self):
        slots = [
            {"node": "worker-a", "model": "m", "state": "ready",
             "in_flight": 0, "memory_gib": 80.0},
        ]
        routing = {}
        busy = {"node": "worker-b", "state": "empty", "memory_gib": 80.0}
        free = {"node": "worker-c", "state": "empty", "memory_gib": 80.0}
        with_busy = sched_nodes.replica_rank(routing, slots, "spread", "m", busy)
        # worker-b carries no replica of m, same as worker-c; load ties at 0,
        # so memory decides.
        self.assertEqual(with_busy[0], 0)
        self.assertEqual(with_busy[1], 0.0)
        self.assertEqual(with_busy[2], 80.0)
        small = {"node": "worker-d", "state": "empty", "memory_gib": 48.0}
        self.assertLess(
            sched_nodes.replica_rank(routing, slots, "spread", "m", small),
            sched_nodes.replica_rank(routing, slots, "spread", "m", busy))
        self.assertEqual(free["node"], "worker-c")


class ProbeSeedsTests(unittest.TestCase):
    """probe_seeds against a live fake backend and a dead one, in process."""

    def setUp(self):
        self.live = FakeBackend().start()
        dead = FakeBackend().start()
        dead.stop()  # port refuses connections instantly
        self.dead_url = dead.url
        self.addCleanup(self.live.stop)

    def _server(self, nodes, seeds, threshold=1, timeout=1.0):
        cfg = {
            "nodes": nodes,
            "discovery": {"mode": "file", "seeds": seeds},
            "gateway": {"node_health_timeout_s": timeout,
                        "node_failure_threshold": threshold},
        }
        return SimpleNamespace(
            cfg=cfg,
            discovered_nodes=set(),
            node_health=node_health.NodeHealth(),
            scheduler=_RecordingScheduler(),
        )

    def test_healthy_and_dead_seeds_drive_transitions(self):
        server = self._server({
            "worker-a": {"url": self.live.url},
            "worker-b": {"url": self.dead_url},
        }, ["worker-a", "worker-b"])
        results = node_discovery.probe_seeds(server)
        by_seed = {r["seed"]: r for r in results}
        self.assertTrue(by_seed["worker-a"]["ok"])
        self.assertEqual(by_seed["worker-a"]["node"], "worker-a")
        self.assertIsNone(by_seed["worker-a"]["error"])
        self.assertFalse(by_seed["worker-b"]["ok"])
        self.assertEqual(by_seed["worker-b"]["node"], "worker-b")
        self.assertTrue(by_seed["worker-b"]["error"])
        # Threshold 1: the dead node went down on its first failed probe.
        self.assertEqual(server.scheduler.down, ["worker-b"])
        states = {e["name"]: e["state"] for e in server.node_health.snapshot([])}
        self.assertEqual(states, {"worker-a": "healthy", "worker-b": "down"})

    def test_recovery_probe_re_marks_node_up(self):
        server = self._server({"worker-a": {"url": self.live.url}}, ["worker-a"])
        server.node_health.mark_node_down_now("worker-a", "test failure")
        results = node_discovery.probe_seeds(server)
        self.assertTrue(results[0]["ok"])
        self.assertEqual(server.scheduler.up, ["worker-a"])
        self.assertFalse(server.node_health.is_node_down("worker-a"))

    def test_seed_matches_by_url_with_trailing_slash(self):
        server = self._server({"worker-a": {"url": self.live.url}},
                              [self.live.url + "/"])
        results = node_discovery.probe_seeds(server)
        self.assertEqual(results[0]["node"], "worker-a")
        self.assertTrue(results[0]["ok"])

    def test_unmatched_seed_reported_without_probing(self):
        server = self._server({"worker-a": {"url": self.live.url}}, ["ghost"])
        results = node_discovery.probe_seeds(server)
        self.assertEqual(len(results), 1)
        self.assertIsNone(results[0]["node"])
        self.assertFalse(results[0]["ok"])
        self.assertEqual(results[0]["error"],
                         "no configured node matches this seed")
        self.assertEqual(results[0]["seed"], "ghost")


class DiscoveryIntoTests(unittest.TestCase):
    """discover_into merges into the live config and records added names."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-dist-into-")
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)

    def _path(self, document):
        path = os.path.join(self.tmp, "nodes.json")
        with open(path, "w", encoding="utf-8") as handle:
            json.dump(document, handle)
        return path

    def test_merge_records_added_and_overridden(self):
        path = self._path({"nodes": {
            "static-one": {"url": "http://192.0.2.99:8100"},
            "new-one": {"url": DEAD_NODE_URL},
        }})
        server = _FakeServer({
            "nodes": {"static-one": {"url": "http://192.0.2.10:8100",
                                     "weight": 9.0}},
            "discovery": {"mode": "file", "file": path},
        })
        outcome = node_discovery.discover_into(server)
        self.assertEqual(outcome, {"mode": "file", "added": ["new-one"],
                                   "overridden": ["static-one"],
                                   "total_nodes": 2})
        self.assertEqual(server.cfg["nodes"]["static-one"]["url"],
                         "http://192.0.2.10:8100")
        self.assertEqual(server.cfg["nodes"]["static-one"]["weight"], 9.0)
        self.assertIn("new-one", server.cfg["nodes"])
        self.assertEqual(server.discovered_nodes, {"new-one"})

    def test_broken_source_raises_value_error(self):
        server = _FakeServer({"discovery": {"mode": "file",
                                            "file": os.path.join(self.tmp, "no.json")}})
        with self.assertRaises(ValueError):
            node_discovery.discover_into(server)
        self.assertEqual(server.discovered_nodes, set())

    def test_discovered_names_copies_server_state(self):
        server = _FakeServer({})
        server.discovered_nodes = {"worker-a"}
        names = node_discovery.discovered_names(server)
        names.add("worker-b")
        self.assertEqual(server.discovered_nodes, {"worker-a"})

    def test_run_startup_static_mode_is_noop(self):
        server = _FakeServer({"nodes": {"worker-a": {"url": DEAD_NODE_URL}},
                              "discovery": {"mode": "static"}})
        node_discovery.run_startup(server)
        self.assertEqual(server.discovered_nodes, set())
        self.assertIn("worker-a", server.cfg["nodes"])

    def test_run_startup_broken_source_logs_and_continues(self):
        server = _FakeServer({"discovery": {"mode": "file",
                                            "file": os.path.join(self.tmp, "no.json")}})
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            node_discovery.run_startup(server)
        self.assertIn("node discovery failed", err.getvalue())


class DiscoveryRefreshLoopTests(unittest.TestCase):
    """The background refresh loop: daemon thread, stop() ends it, broken
    sources are logged and never fatal."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-dist-loop-")
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)

    def test_stopped_loop_returns_immediately(self):
        server = _FakeServer({"discovery": {"mode": "file",
                                            "file": os.path.join(self.tmp, "x.json")}})
        loop = node_discovery.DiscoveryRefreshLoop(server)
        loop.stop()
        loop.run()  # returns without running a discovery cycle
        self.assertEqual(server.discovered_nodes, set())

    def test_refresh_picks_up_new_node_then_stops(self):
        path = os.path.join(self.tmp, "nodes.json")
        with open(path, "w", encoding="utf-8") as handle:
            json.dump({"nodes": {}}, handle)
        server = _FakeServer({"nodes": {}, "discovery": {
            "mode": "file", "file": path, "refresh_s": 0.25}})
        loop = node_discovery.DiscoveryRefreshLoop(server)
        loop.start()
        self.addCleanup(loop.join)
        try:
            # Add a node to the source; the loop re-reads it every cycle.
            with open(path, "w", encoding="utf-8") as handle:
                json.dump({"nodes": {"worker-late": {"url": DEAD_NODE_URL}}}, handle)
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                if "worker-late" in server.cfg["nodes"]:
                    break
                time.sleep(0.05)
            self.assertIn("worker-late", server.cfg["nodes"])
            self.assertEqual(server.discovered_nodes, {"worker-late"})
        finally:
            loop.stop()
            loop.join(timeout=5)
        self.assertFalse(loop.is_alive())

    def test_broken_source_is_logged_not_fatal(self):
        server = _FakeServer({"discovery": {"mode": "file",
                                            "file": os.path.join(self.tmp, "gone.json"),
                                            "refresh_s": 0.25}})
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            loop = node_discovery.DiscoveryRefreshLoop(server)
            loop.start()
            time.sleep(0.4)  # past the 0.25 floor: at least one failed cycle
            loop.stop()
            loop.join(timeout=5)
        self.assertIn("discovery refresh failed", err.getvalue())
        self.assertFalse(loop.is_alive())

    def test_stop_event_does_not_shadow_thread_stop(self):
        # Python 3.9's Thread.join() calls self._stop(); storing an Event on
        # self._stop raises TypeError: 'Event' object is not callable.
        server = _FakeServer({"discovery": {"mode": "static", "refresh_s": 0}})
        loop = node_discovery.DiscoveryRefreshLoop(server)
        self.assertIsInstance(loop.stop_event, threading.Event)
        self.assertNotIsInstance(getattr(loop, "_stop", None), threading.Event)
        self.assertTrue(callable(getattr(loop, "_stop", lambda: None)))
        loop.start()
        loop.stop()
        loop.join(timeout=5)
        self.assertFalse(loop.is_alive())


if __name__ == "__main__":
    unittest.main()

