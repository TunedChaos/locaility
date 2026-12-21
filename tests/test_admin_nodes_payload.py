# tests/test_admin_nodes_payload.py
"""GET /admin/nodes contract tests (issue #33: Nodes card / shared node-view
payload), split out of tests/test_distributed_routing.py to keep both files
under the line limit.

The endpoint (and the dashboard WebSocket snapshot) is backed by the shared
node-view payload builder, node_view.build_nodes_payload(server), on the
Python gateway and gateway/src/node_view.rs on the Rust gateway. This file
exercises that builder directly with a fake server: it must return a "host"
summary for the local gateway plus one enriched worker entry per remote node,
carrying the routing fields, the slot allowance, and the non-secret security
badges. Secret token and signing-key values never appear anywhere in the
payload (the Rust half is covered by gateway/src/node_view_tests.rs and
tests/test_dashboard_ws.py).

Remote-node fixtures use RFC 5737 documentation addresses.

Run with:  python3 -m unittest tests/test_admin_nodes_payload.py -v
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


class _PayloadScheduler:
    """The two scheduler methods node_view.build_nodes_payload reads: the
    slot entries and the (slot, node) pairs for the health snapshot."""

    def __init__(self, slots):
        self._slots = slots

    def snapshot_slots(self):
        return [dict(s) for s in self._slots]

    def health_slot_pairs(self):
        return [(s["name"], s.get("node", "local")) for s in self._slots]


class AdminNodesPayloadTests(unittest.TestCase):
    """The GET /admin/nodes contract (issue #33), verified against the
    shared node-view payload builder that backs the endpoint on both
    gateways: a "host" summary for the local gateway plus one enriched
    entry per remote worker carrying the routing fields, the slot
    allowance, and the non-secret security badges. Secret token and
    signing-key values never appear anywhere in the payload."""

    def _set_env(self, var, value=None):
        """Set or unset one env var for this test, restoring the previous
        state on cleanup."""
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

        self.addCleanup(restore)

    def test_host_summary_and_enriched_workers(self):
        # worker-a gets a signing key and a token (both secret values that
        # must never leak); worker-b falls back to the default token env,
        # which stays unset so it reports unsigned.
        self._set_env("LOCAILITY_ADMIN_TOKEN", None)
        self._set_env("LOCAILITY_NODE_TOKEN", None)
        self._set_env("LOCAILITY_DIST_TOK", "dist-secret-token-value")
        self._set_env("LOCAILITY_DIST_KEY", "dist-secret-signing-key")
        cfg = {
            "gateway": {"host": "127.0.0.1", "port": 18770,
                        "admin_token_env": "LOCAILITY_ADMIN_TOKEN"},
            "nodes": {
                "worker-a": {
                    "url": "http://192.0.2.10:18770",
                    "token_env": "LOCAILITY_DIST_TOK",
                    "signing_key_env": "LOCAILITY_DIST_KEY",
                    "tags": ["gpu"],
                    "weight": 2.5,
                    "priority": 7,
                    "enabled": False,
                },
                "worker-b": {
                    "url": "https://198.51.100.7:18770",
                    "node_id": "worker-b-id",
                },
            },
            "discovery": {"mode": "file"},
        }
        slots = [
            {"name": "host-slot", "node": "local", "memory_gib": 8.0,
             "max_concurrency": 2, "in_flight": 0, "model": None},
            {"name": "a-slot", "node": "worker-a", "memory_gib": 16.0,
             "max_concurrency": 3, "in_flight": 1, "model": "qwen4"},
        ]
        health = node_health.NodeHealth()
        health.sync_config(cfg)
        server = SimpleNamespace(
            cfg=cfg,
            discovered_nodes={"worker-a"},  # worker-b stays a static entry
            node_health=health,
            scheduler=_PayloadScheduler(slots),
        )

        host, entries = node_view.build_nodes_payload(server)

        # The host summary describes the local gateway.
        self.assertEqual(host["role"], "host")
        self.assertEqual(host["name"], "local")

        self.assertEqual(len(entries), 2)
        by_name = {e["name"]: e for e in entries}
        a = by_name["worker-a"]
        for key in ("role", "memory_gib", "max_concurrency", "in_flight",
                    "models", "transport", "signed", "identity_pinned",
                    "ca_verified", "weight", "priority", "tags", "enabled",
                    "source"):
            self.assertIn(key, a)
        self.assertEqual(a["role"], "worker")
        self.assertEqual(a["memory_gib"], 16.0)
        self.assertEqual(a["max_concurrency"], 3)
        self.assertEqual(a["in_flight"], 1)
        self.assertEqual(a["models"], ["qwen4"])
        self.assertEqual(a["transport"], "http")
        self.assertTrue(a["signed"])
        self.assertFalse(a["identity_pinned"])
        self.assertFalse(a["ca_verified"])
        self.assertEqual(a["weight"], 2.5)
        self.assertEqual(a["priority"], 7)
        self.assertEqual(a["tags"], ["gpu"])
        self.assertFalse(a["enabled"])
        self.assertEqual(a["source"], "discovered")

        b = by_name["worker-b"]
        for key in ("role", "memory_gib", "max_concurrency", "in_flight",
                    "models", "transport", "signed", "identity_pinned",
                    "ca_verified", "weight", "priority", "tags", "enabled",
                    "source"):
            self.assertIn(key, b)
        self.assertEqual(b["role"], "worker")
        self.assertEqual(b["memory_gib"], 0.0)
        self.assertEqual(b["models"], [])
        self.assertEqual(b["transport"], "https")
        self.assertFalse(b["signed"])
        self.assertTrue(b["identity_pinned"])
        self.assertTrue(b["ca_verified"])
        self.assertEqual(b["weight"], 1.0)
        self.assertEqual(b["priority"], 0)
        self.assertEqual(b["tags"], [])
        self.assertTrue(b["enabled"])
        self.assertEqual(b["source"], "static")

        # No secret material anywhere in the payload: only the non-secret
        # booleans above, never token or signing-key values.
        rendered = json.dumps({"host": host, "nodes": entries})
        self.assertNotIn("dist-secret-token-value", rendered)
        self.assertNotIn("dist-secret-signing-key", rendered)


if __name__ == "__main__":
    unittest.main()