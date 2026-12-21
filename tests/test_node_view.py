# tests/test_node_view.py
"""Unit tests for the shared node-view payload (issue #33): transport
classification, slot rollup, and the host/worker payload builder. Python
mirror of gateway/src/node_view_tests.rs. Only RFC 5737 documentation
addresses appear here, and no test asserts on a token or signing-key value.

Run with:  python3 -m unittest tests.test_node_view -v
"""

import json
import os
import sys
import unittest
from pathlib import Path
from types import SimpleNamespace

REPO_ROOT = Path(__file__).resolve().parents[1]
for _p in (str(REPO_ROOT), str(REPO_ROOT / "src"), str(REPO_ROOT / "tests")):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from locaility import node_health, node_view  # noqa: E402


def _slot_entry(name, node, mem, conc, inflight, model):
    """One scheduler slot entry in the shape of Scheduler._slot_entry."""
    return {
        "name": name,
        "role": "general",
        "node": node,
        "memory_gib": mem,
        "max_concurrency": conc,
        "model": model,
        "state": "empty",
        "in_flight": inflight,
    }


class _FakeScheduler:
    """The two scheduler methods build_nodes_payload reads: the slot entries
    and the (slot, node) pairs for the health snapshot."""

    def __init__(self, slots):
        self._slots = slots

    def snapshot_slots(self):
        return [dict(s) for s in self._slots]

    def health_slot_pairs(self):
        return [(s["name"], s.get("node", "local")) for s in self._slots]


class _EnvGuard:
    """Set or remove one env var for a test and restore the previous state on
    cleanup, mirroring kit::test_env::EnvGuard in the Rust tests."""

    def __init__(self, test, var, value=None):
        had = var in os.environ
        old = os.environ.get(var)
        if value is None:
            os.environ.pop(var, None)
        else:
            os.environ[var] = value

        def restore():
            if had:
                os.environ[var] = old
            else:
                os.environ.pop(var, None)

        test.addCleanup(restore)


class ClassifyTransportTests(unittest.TestCase):
    """classify_transport matches the dashboard security badges."""

    def test_matches_security_badges(self):
        self.assertEqual(
            node_view.classify_transport("https://node1.example:18770"), "https")
        self.assertEqual(
            node_view.classify_transport("HTTPS://NODE1.EXAMPLE:443/health"),
            "https")
        self.assertEqual(
            node_view.classify_transport("http://127.0.0.1:18770"),
            "http-loopback")
        self.assertEqual(
            node_view.classify_transport("http://localhost:18770"),
            "http-loopback")
        self.assertEqual(
            node_view.classify_transport("http://[::1]:18770"), "http-loopback")
        self.assertEqual(
            node_view.classify_transport("http://192.0.2.10:18770"), "http")
        self.assertEqual(
            node_view.classify_transport("http://198.51.100.7/health"), "http")


class RoundTests(unittest.TestCase):
    """round_1 keeps one decimal place."""

    def test_keeps_one_decimal(self):
        self.assertEqual(node_view.round_1(20.75), 20.8)
        self.assertEqual(node_view.round_1(3.0), 3.0)
        self.assertEqual(node_view.round_1(0.04), 0.0)


class SlotRollupTests(unittest.TestCase):
    """slot_rollup sums per-node slot entries and dedups models."""

    def test_sums_and_dedups(self):
        slots = [
            _slot_entry("s1", "local", 8.0, 2, 1, "qwen4"),
            _slot_entry("s2", "w1", 16.0, 3, 2, "zephyr"),
            _slot_entry("s3", "w1", 4.0, 1, 0, "qwen4"),
            _slot_entry("s4", "w1", 2.0, 1, 0, "qwen4"),
            _slot_entry("s5", "w2", 32.0, 4, 0, None),
            # A slot with no "node" key counts as local.
            {"name": "s6", "memory_gib": 2.0, "max_concurrency": 1,
             "in_flight": 0, "model": None},
        ]
        names, mem, conc, inflight, models = node_view.slot_rollup(slots, "w1")
        self.assertEqual(names, ["s2", "s3", "s4"])
        self.assertEqual(mem, 22.0)
        self.assertEqual(conc, 5)
        self.assertEqual(inflight, 2)
        self.assertEqual(models, ["qwen4", "zephyr"])

        names, mem, conc, inflight, models = node_view.slot_rollup(slots, "local")
        self.assertEqual(names, ["s1", "s6"])
        self.assertEqual(mem, 10.0)
        self.assertEqual(conc, 3)
        self.assertEqual(inflight, 1)
        self.assertEqual(models, ["qwen4"])

        names, mem, conc, inflight, models = node_view.slot_rollup(slots, "w2")
        self.assertEqual(names, ["s5"])
        self.assertEqual(mem, 32.0)
        self.assertEqual(conc, 4)
        self.assertEqual(inflight, 0)
        self.assertEqual(models, [])


class SigningKeyTests(unittest.TestCase):
    """node_has_signing_key falls back to the token env, never echoes values."""

    def test_falls_back_to_token_env(self):
        _EnvGuard(self, "LOCAILITY_NODE_VIEW_TOK", "a,b")
        _EnvGuard(self, "LOCAILITY_NODE_VIEW_ABSENT", None)
        n = {"signing_key_env": None,
             "token_env": "LOCAILITY_NODE_VIEW_TOK"}
        self.assertTrue(node_view.node_has_signing_key(n))
        # A blank signing_key_env still falls back to the token env.
        n["signing_key_env"] = "   "
        self.assertTrue(node_view.node_has_signing_key(n))
        # A signing_key_env pointing at an unset var reports false; the value
        # of the fallback token env is never consulted.
        n["signing_key_env"] = "LOCAILITY_NODE_VIEW_ABSENT"
        self.assertFalse(node_view.node_has_signing_key(n))


class BuildNodesPayloadTests(unittest.TestCase):
    """build_nodes_payload reports the host summary and enriched workers."""

    def _server(self, cfg, slots, discovered=None):
        health = node_health.NodeHealth()
        health.sync_config(cfg)
        return SimpleNamespace(
            cfg=cfg,
            discovered_nodes=set(discovered or ()),
            node_health=health,
            scheduler=_FakeScheduler(slots),
        )

    def test_reports_host_and_workers(self):
        # No admin token, no node tokens, no signing key until set below.
        _EnvGuard(self, "LOCAILITY_ADMIN_TOKEN", None)
        _EnvGuard(self, "LOCAILITY_NODE_TOKEN", None)
        _EnvGuard(self, "LOCAILITY_NODE_VIEW_KEY", None)
        _EnvGuard(self, "LOCAILITY_NODE_VIEW_TOK", None)

        cfg = {
            "gateway": {"host": "127.0.0.1", "port": 18770,
                        "admin_token_env": "LOCAILITY_ADMIN_TOKEN"},
            "nodes": {
                "w1": {
                    "url": "http://192.0.2.10:18770",
                    "token_env": "LOCAILITY_NODE_VIEW_TOK",
                    "signing_key_env": "LOCAILITY_NODE_VIEW_KEY",
                    "tags": ["gpu"],
                    "weight": 2.5,
                    "priority": 7,
                    "enabled": False,
                    # Whitespace-only node_id: configured but not pinned.
                    "node_id": "   ",
                },
                "w2": {
                    "url": "https://w2.example:18770",
                    "node_id": "w2-id",
                },
                "w3": {
                    "url": "http://127.0.0.1:18770",
                    "token_env": "LOCAILITY_NODE_VIEW_TOK",
                },
            },
            "discovery": {"mode": "file"},
        }
        slots = [
            _slot_entry("host-a", "local", 8.0, 2, 0, None),
            _slot_entry("w1-a", "w1", 16.0, 3, 0, None),
            _slot_entry("w1-b", "w1", 4.0, 1, 0, None),
        ]
        # w1 is discovered; w2 and w3 are static config entries.
        server = self._server(cfg, slots, discovered=["w1"])
        # w1 carries a signing key; w2 and w3 fall back to the token env,
        # which is set only for w3's var.
        _EnvGuard(self, "LOCAILITY_NODE_VIEW_KEY", "test-signing-key")
        _EnvGuard(self, "LOCAILITY_NODE_VIEW_TOK", "a-token")

        host, entries = node_view.build_nodes_payload(server)

        # Host summary: local slots only, no secrets, admin auth off.
        self.assertEqual(host["name"], "local")
        self.assertEqual(host["role"], "host")
        self.assertEqual(host["state"], "healthy")
        self.assertEqual(host["url"], "http://127.0.0.1:18770")
        self.assertEqual(host["slots"], ["host-a"])
        self.assertEqual(host["memory_gib"], 8.0)
        self.assertEqual(host["max_concurrency"], 2)
        self.assertEqual(host["in_flight"], 0)
        self.assertEqual(host["models"], [])
        self.assertFalse(host["admin_auth"])
        self.assertEqual(host["discovery_mode"], "file")

        self.assertEqual(len(entries), 3)
        by_name = {e["name"]: e for e in entries}
        w1 = by_name["w1"]
        self.assertEqual(w1["role"], "worker")
        self.assertEqual(w1["source"], "discovered")
        self.assertEqual(w1["tags"], ["gpu"])
        self.assertEqual(w1["weight"], 2.5)
        self.assertEqual(w1["priority"], 7)
        self.assertFalse(w1["enabled"])
        self.assertEqual(w1["memory_gib"], 20.0)
        self.assertEqual(w1["max_concurrency"], 4)
        self.assertEqual(w1["transport"], "http")
        self.assertTrue(w1["signed"])
        self.assertFalse(w1["identity_pinned"])
        self.assertFalse(w1["ca_verified"])
        # Health-monitor keys survive the enrichment.
        self.assertEqual(w1["state"], "healthy")
        self.assertIsInstance(w1["url"], str)
        self.assertIn("last_checked_at", w1)

        w2 = by_name["w2"]
        self.assertEqual(w2["role"], "worker")
        self.assertEqual(w2["source"], "static")
        self.assertEqual(w2["transport"], "https")
        self.assertFalse(w2["signed"])
        self.assertTrue(w2["identity_pinned"])
        self.assertTrue(w2["ca_verified"])
        self.assertEqual(w2["memory_gib"], 0.0)
        self.assertEqual(w2["models"], [])

        w3 = by_name["w3"]
        self.assertEqual(w3["transport"], "http-loopback")
        self.assertTrue(w3["signed"])
        self.assertFalse(w3["identity_pinned"])
        self.assertFalse(w3["ca_verified"])

        # No secret material anywhere in the payload.
        rendered = json.dumps({"host": host, "nodes": entries})
        self.assertNotIn("test-signing-key", rendered)
        self.assertNotIn("a-token", rendered)

    def test_brackets_ipv6_host(self):
        _EnvGuard(self, "LOCAILITY_ADMIN_TOKEN", None)
        cfg = {
            "gateway": {"host": "::1", "port": 18770,
                        "admin_token_env": "LOCAILITY_ADMIN_TOKEN"},
        }
        server = self._server(cfg, [])
        host, entries = node_view.build_nodes_payload(server)
        self.assertEqual(host["url"], "http://[::1]:18770")
        self.assertEqual(entries, [])


if __name__ == "__main__":
    unittest.main()