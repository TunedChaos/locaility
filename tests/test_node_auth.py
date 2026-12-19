# tests/test_node_auth.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Node authentication tests: token rotation/revocation, worker identity,
and a real local HTTP worker accepting and rejecting coordinators."""

import json
import os
import sys
import threading
import unittest
import urllib.error
import urllib.request
from http.server import ThreadingHTTPServer
from pathlib import Path

SRC_DIR = str(Path(__file__).resolve().parents[1] / "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from locaility import node_agent, nodes  # noqa: E402


class StubService:
    """Minimal node service so the HTTP handler can serve without a runtime."""

    def handle_health(self):
        return {"status": "ok"}

    def handle_hardware(self):
        return {"gpus": []}

    def handle_slots(self):
        return {"slots": [], "assignments": {}}

    def handle_load(self, payload):
        return {"url": "http://127.0.0.1:9", "api_model": payload.get("model")}

    def handle_unload(self, payload):
        return {"ok": True}

    def handle_down(self):
        return {"ok": True}


class ParseTokensTests(unittest.TestCase):
    def test_splits_trims_and_drops_empties(self):
        self.assertEqual(node_agent.parse_tokens("a,b"), ["a", "b"])
        self.assertEqual(node_agent.parse_tokens(" a , , b "), ["a", "b"])
        self.assertEqual(node_agent.parse_tokens("solo"), ["solo"])
        self.assertEqual(node_agent.parse_tokens(""), [])
        self.assertEqual(node_agent.parse_tokens(" , ,"), [])
        self.assertEqual(node_agent.parse_tokens(None), [])


class CheckBearerTests(unittest.TestCase):
    def test_single_token(self):
        self.assertTrue(node_agent.check_bearer("Bearer sec", "sec"))
        self.assertFalse(node_agent.check_bearer("Bearer wrong", "sec"))
        self.assertFalse(node_agent.check_bearer(None, "sec"))
        self.assertFalse(node_agent.check_bearer("Basic dXNlcjpwYXNz", "sec"))

    def test_open_when_no_token_configured(self):
        self.assertTrue(node_agent.check_bearer(None, None))
        self.assertTrue(node_agent.check_bearer(None, ""))
        self.assertTrue(node_agent.check_bearer("Bearer anything", ""))

    def test_rotation_accepts_both_then_revokes_old(self):
        # Rotation window: worker holds "old,new".
        self.assertTrue(node_agent.check_bearer("Bearer old", "old,new"))
        self.assertTrue(node_agent.check_bearer("Bearer new", "old,new"))
        self.assertFalse(node_agent.check_bearer("Bearer revoked", "old,new"))
        # Revocation complete: only "new" remains.
        self.assertTrue(node_agent.check_bearer("Bearer new", "new"))
        self.assertFalse(node_agent.check_bearer("Bearer old", "new"))


class CheckBearerReasonTests(unittest.TestCase):
    def test_reasons(self):
        self.assertEqual(
            node_agent.check_bearer_reason(None, "sec"),
            (False, "missing authorization header"),
        )
        self.assertEqual(
            node_agent.check_bearer_reason("Basic abc", "sec"),
            (False, "invalid authorization scheme"),
        )
        self.assertEqual(
            node_agent.check_bearer_reason("Bearer wrong", "sec"),
            (False, "invalid bearer token"),
        )
        self.assertEqual(node_agent.check_bearer_reason("Bearer sec", "sec"), (True, None))
        self.assertEqual(
            node_agent.check_bearer_reason("Bearer new", "old,new"), (True, None)
        )
        self.assertEqual(node_agent.check_bearer_reason(None, None), (True, None))

    def test_reason_never_contains_token(self):
        ok, reason = node_agent.check_bearer_reason("Bearer wrong-token-value", "sec")
        self.assertFalse(ok)
        self.assertNotIn("wrong-token-value", reason)


class VerifyWorkerIdentityTests(unittest.TestCase):
    def test_skipped_when_not_configured(self):
        node_agent.verify_worker_identity(None, None, None, "gpu1")
        node_agent.verify_worker_identity("", None, None, "gpu1")

    def test_header_and_body_matches(self):
        node_agent.verify_worker_identity("gpu1", "gpu1", None, "gpu1")
        node_agent.verify_worker_identity("gpu1", None, "gpu1", "gpu1")
        # Header wins over body.
        node_agent.verify_worker_identity("gpu1", "gpu1", "gpu2", "gpu1")

    def test_mismatch_and_missing(self):
        with self.assertRaises(ValueError) as ctx:
            node_agent.verify_worker_identity("gpu1", "gpu2", None, "gpu1")
        msg = str(ctx.exception)
        self.assertIn("identity mismatch", msg)
        self.assertIn("gpu1", msg)
        self.assertIn("gpu2", msg)
        with self.assertRaises(ValueError) as ctx:
            node_agent.verify_worker_identity("gpu1", None, None, "gpu1")
        self.assertIn("got ''", str(ctx.exception))


class ResolveNodeTests(unittest.TestCase):
    CFG = {
        "nodes": {
            "gpu1": {"url": "http://host-a:18770", "node_id": "worker-1"},
            "gpu2": {"url": "http://host-b:18770"},
        }
    }

    def test_resolve_known(self):
        entry = nodes.resolve_node(self.CFG, "gpu1")
        self.assertEqual(entry["url"], "http://host-a:18770")
        self.assertEqual(entry["node_id"], "worker-1")
        self.assertIsNone(nodes.resolve_node(self.CFG, "gpu2")["node_id"])

    def test_resolve_unknown(self):
        with self.assertRaises(ValueError) as ctx:
            nodes.resolve_node(self.CFG, "nope")
        self.assertEqual(str(ctx.exception), "unknown node 'nope'")


class NodeClientHeaderTests(unittest.TestCase):
    def setUp(self):
        self._saved = os.environ.get("LOCAILITY_TEST_NODE_TOKEN")
        os.environ["LOCAILITY_TEST_NODE_TOKEN"] = "first-token,second-token"

    def tearDown(self):
        if self._saved is None:
            os.environ.pop("LOCAILITY_TEST_NODE_TOKEN", None)
        else:
            os.environ["LOCAILITY_TEST_NODE_TOKEN"] = self._saved

    def test_sends_first_token_only(self):
        client = nodes.NodeClient(
            {"name": "n", "url": "http://x:1", "token_env": "LOCAILITY_TEST_NODE_TOKEN"}
        )
        self.assertEqual(client.headers()["Authorization"], "Bearer first-token")


class LiveWorkerTests(unittest.TestCase):
    """Real local HTTP worker: accepted and rejected connections."""

    def setUp(self):
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), node_agent.NodeHTTPHandler)
        self.server.service = StubService()
        self.server.expected_token = None
        self.server.node_id = None
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)

    def _url(self, path):
        return "http://127.0.0.1:%d%s" % (self.port, path)

    def _get(self, path, token=None):
        headers = {}
        if token:
            headers["Authorization"] = "Bearer " + token
        req = urllib.request.Request(self._url(path), headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=5) as resp:
                return resp.status, json.loads(resp.read().decode()), dict(resp.headers)
        except urllib.error.HTTPError as exc:
            try:
                return exc.code, json.loads(exc.read().decode() or "{}"), dict(exc.headers or {})
            finally:
                exc.close()

    def test_valid_token_accepted_missing_and_wrong_rejected(self):
        self.server.expected_token = "sec"
        status, body, _ = self._get("/slots", token="sec")
        self.assertEqual(status, 200)
        self.assertEqual(body.get("slots"), [])
        status, body, _ = self._get("/slots")
        self.assertEqual(status, 401)
        self.assertEqual(body["error"]["code"], "unauthorized")
        self.assertEqual(body["error"]["message"], "missing authorization header")
        status, body, _ = self._get("/slots", token="wrong")
        self.assertEqual(status, 401)
        self.assertEqual(body["error"]["message"], "invalid bearer token")

    def test_rotation_then_revocation(self):
        # Rotation window: both tokens accepted.
        self.server.expected_token = "old,new"
        self.assertEqual(self._get("/slots", token="old")[0], 200)
        self.assertEqual(self._get("/slots", token="new")[0], 200)
        # Revocation: old token dropped, only new accepted.
        self.server.expected_token = "new"
        self.assertEqual(self._get("/slots", token="old")[0], 401)
        self.assertEqual(self._get("/slots", token="new")[0], 200)

    def test_node_id_echoed_in_body_and_header(self):
        self.server.node_id = "worker-1"
        status, body, headers = self._get("/health")
        self.assertEqual(status, 200)
        self.assertEqual(body.get("node_id"), "worker-1")
        echoed = {k.lower(): v for k, v in headers.items()}.get("x-locaility-node-id")
        self.assertEqual(echoed, "worker-1")

    def test_client_accepts_matching_node_id(self):
        self.server.node_id = "worker-1"
        client = nodes.NodeClient(
            {"name": "gpu1", "url": self._url(""), "node_id": "worker-1"}
        )
        health = client.health()
        self.assertEqual(health["status"], "ok")
        self.assertEqual(health["node_id"], "worker-1")

    def test_client_rejects_mismatched_node_id(self):
        self.server.node_id = "worker-1"
        client = nodes.NodeClient(
            {"name": "gpu1", "url": self._url(""), "node_id": "worker-2"}
        )
        with self.assertRaises(RuntimeError) as ctx:
            client.health()
        self.assertIn("identity mismatch", str(ctx.exception))

    def test_client_rejected_without_token(self):
        self.server.expected_token = "sec"
        client = nodes.NodeClient({"name": "gpu1", "url": self._url(""), "token_env": "LOCAILITY_TEST_ABSENT"})
        os.environ.pop("LOCAILITY_TEST_ABSENT", None)
        with self.assertRaises(RuntimeError) as ctx:
            client.slots()
        self.assertIn("HTTP 401", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()