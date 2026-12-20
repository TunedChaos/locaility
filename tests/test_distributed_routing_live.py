# tests/test_distributed_routing_live.py
"""Live gateway tests for distributed node discovery (issue #1, Python
parity of Pass A): startup discovery, POST /admin/nodes/discover with seed
probing, and the enriched GET /admin/nodes against a real gateway
subprocess driven by a config file on disk.

Mirrors the live coverage in gateway/src/node_discovery_tests.rs and the
live-test conventions of tests/test_node_failover_live.py: fake workers on
127.0.0.1 via tests/fake_backend.py, a dead worker fixture from a stopped
fake backend (instant connection refusal), and RFC 5737 addresses for node
urls that must never be probed. Tokens, signing keys, and signatures are
never logged or echoed.

Startup discovery (discovery.mode != "static") merges the source before the
first request is served and probes the configured seeds once (Rust parity),
so a later POST /admin/nodes/discover reports every previously merged name
as overridden, not added.

Run with:  python3 -m unittest tests/test_distributed_routing_live.py -v
"""

import json
import os
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
for _p in (str(REPO_ROOT), str(REPO_ROOT / "src"), str(REPO_ROOT / "tests")):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from distributed_support import FakeBackend, _LiveGateway  # noqa: E402


class LiveDiscoveryTests(unittest.TestCase):
    """Startup discovery, POST /admin/nodes/discover with seed probing, and
    the enriched GET /admin/nodes against a real gateway subprocess."""

    def setUp(self):
        self.live = FakeBackend().start()
        dead = FakeBackend().start()
        dead.stop()  # port refuses connections instantly
        self.dead_url = dead.url
        self.tmp = tempfile.mkdtemp(prefix="locaility-dist-live-")
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)

    def tearDown(self):
        self.live.stop()

    def _discovery_file(self, document):
        path = os.path.join(self.tmp, "nodes.json")
        with open(path, "w", encoding="utf-8") as fh:
            json.dump(document, fh)
        return path

    def _cfg(self, discovery_path, seeds, nodes=None):
        cfg = {
            "discovery": {"mode": "file", "file": discovery_path, "seeds": seeds},
            "gateway": {"node_health_interval_s": 0,  # probing is manual here
                        "node_health_timeout_s": 1.0,
                        "node_failure_threshold": 1},
            "slots": [{"name": "slot1", "node": "local", "memory_gib": 10}],
            "models": {"m": {"memory_gib": 8, "url": "http://127.0.0.1:9"}},
        }
        if nodes:
            cfg["nodes"] = nodes
        return cfg

    def test_startup_discovery_then_post_discover_probes_seeds(self):
        path = self._discovery_file({"nodes": {
            "worker-a": {"url": self.live.url, "tags": ["fast"],
                         "weight": 3.0, "priority": 5},
            "worker-b": {"url": self.dead_url},
        }})
        gw = _LiveGateway(self._cfg(path, ["worker-a", "worker-b"]))
        try:
            # Startup discovery (mode != "static") merged the nodes before
            # the first request was served, and the startup seed probe ran
            # (Rust parity): worker-a answered /health, worker-b (stopped
            # backend, failure threshold 1) is already marked down.
            nodes = gw.nodes()
            self.assertEqual(set(nodes), {"worker-a", "worker-b"})
            self.assertEqual(nodes["worker-a"]["source"], "discovered")
            self.assertEqual(nodes["worker-b"]["source"], "discovered")
            self.assertEqual(nodes["worker-a"]["tags"], ["fast"])
            self.assertEqual(nodes["worker-a"]["weight"], 3.0)
            self.assertEqual(nodes["worker-a"]["priority"], 5)
            self.assertTrue(nodes["worker-a"]["enabled"])
            self.assertTrue(nodes["worker-b"]["enabled"])
            self.assertEqual(nodes["worker-a"]["state"], "healthy")
            self.assertTrue(nodes["worker-a"]["last_ok_at"])
            self.assertEqual(nodes["worker-b"]["state"], "down")
            self.assertTrue(nodes["worker-b"]["last_error"])

            # POST /admin/nodes/discover: startup already merged both names,
            # so they come back overridden, and the seeds are probed now.
            payload = gw.discover()
            self.assertEqual(payload["discovery"], {
                "mode": "file", "added": [],
                "overridden": ["worker-a", "worker-b"], "total_nodes": 2})
            seeds = {s["seed"]: s for s in payload["seeds"]}
            self.assertEqual(sorted(seeds), ["worker-a", "worker-b"])
            self.assertTrue(seeds["worker-a"]["ok"])
            self.assertEqual(seeds["worker-a"]["node"], "worker-a")
            self.assertFalse(seeds["worker-b"]["ok"])
            self.assertEqual(seeds["worker-b"]["node"], "worker-b")
            self.assertTrue(seeds["worker-b"]["error"])

            # The probe results are visible in the enriched snapshot.
            nodes = gw.nodes()
            self.assertEqual(nodes["worker-a"]["state"], "healthy")
            self.assertEqual(nodes["worker-a"]["consecutive_failures"], 0)
            self.assertTrue(nodes["worker-a"]["last_ok_at"])
            self.assertEqual(nodes["worker-b"]["state"], "down")
            self.assertTrue(nodes["worker-b"]["last_error"])
            self.assertTrue(nodes["worker-b"]["down_since"])
        finally:
            gw.stop()

    def test_static_nodes_win_over_discovered(self):
        path = self._discovery_file({"nodes": {
            "worker-a": {"url": self.live.url, "weight": 3.0},
            "worker-b": {"url": self.dead_url},
        }})
        cfg = self._cfg(path, ["worker-b"], nodes={
            "worker-a": {"url": self.dead_url, "weight": 9.0}})
        gw = _LiveGateway(cfg)
        try:
            nodes = gw.nodes()
            # The static entry kept its url, weight, and the "static" label.
            self.assertEqual(nodes["worker-a"]["url"], self.dead_url)
            self.assertEqual(nodes["worker-a"]["source"], "static")
            self.assertEqual(nodes["worker-a"]["weight"], 9.0)
            self.assertEqual(nodes["worker-b"]["source"], "discovered")

            # Startup merged worker-b (added) and kept static worker-a; the
            # second discover re-merges the same source, so both names are
            # now overridden and nothing is added.
            payload = gw.discover()
            self.assertEqual(payload["discovery"]["added"], [])
            self.assertEqual(payload["discovery"]["overridden"],
                             ["worker-a", "worker-b"])
            self.assertEqual(payload["discovery"]["total_nodes"], 2)
            self.assertEqual(gw.nodes()["worker-a"]["url"], self.dead_url)
        finally:
            gw.stop()


if __name__ == "__main__":
    unittest.main()