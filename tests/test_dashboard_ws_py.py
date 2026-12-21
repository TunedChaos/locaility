# tests/test_dashboard_ws_py.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Dashboard WebSocket (/dashboard/ws) on the Python backup gateway.

Same black-box contract as tests/test_dashboard_ws.py against the Rust
gateway: Node's built-in WebSocket client connects, the server pushes a
snapshot on connect and on change, and the admin token (first message or
Bearer header) gates the socket when one is configured.

Run with:  python3 -m unittest tests.test_dashboard_ws_py -v
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_gateway_http import REPO_ROOT, SRC_DIR, free_port, http_request  # noqa: E402
from tests.ws_support import NODE, WsSession, ws_collect  # noqa: E402

VERSION = (REPO_ROOT / "VERSION").read_text().strip()


class Gateway:
    """The Python backup gateway on a free port, with optional admin token."""

    def __init__(self, token=None):
        self.tmp = tempfile.mkdtemp(prefix="locaility-ws-py-test-")
        self.state = os.path.join(self.tmp, "state")
        os.makedirs(self.state)
        self.port = free_port()
        cfg = {"runtime": "static", "gateway": {"port": self.port},
               "slots": [{"name": "slot1", "role": "general", "memory_gib": 10}],
               "models": {"alpha": {"memory_gib": 8, "url": "http://127.0.0.1:9"}}}
        self.config = os.path.join(self.tmp, "config.json")
        with open(self.config, "w", encoding="utf-8") as fh:
            json.dump(cfg, fh)
        env = dict(os.environ)
        env["PYTHONPATH"] = SRC_DIR + os.pathsep + env.get("PYTHONPATH", "")
        env["LOCAILITY_STATE"] = self.state
        env.pop("LOCAILITY_ADMIN_TOKEN", None)
        if token:
            env["LOCAILITY_ADMIN_TOKEN"] = token
        self.proc = subprocess.Popen(
            [sys.executable, "-m", "locaility.gateway",
             "--config", self.config, "--state-dir", self.state],
            cwd=str(REPO_ROOT), env=env, stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL)
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError("Python backup gateway exited early")
            try:
                if http_request("http://127.0.0.1:%d/health" % self.port, timeout=1)[0] == 200:
                    return
            except Exception:
                pass
            time.sleep(0.1)
        raise RuntimeError("Python backup gateway did not start")

    def stop(self):
        self.proc.terminate()
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        shutil.rmtree(self.tmp, ignore_errors=True)


@unittest.skipUnless(NODE, "node not installed")
class DashboardWebSocketPythonTests(unittest.TestCase):
    def test_snapshot_on_connect_and_dashboard_uses_socket(self):
        gw = Gateway()
        try:
            msgs = ws_collect(gw.port)
            snaps = [m for m in msgs if m.get("type") == "snapshot"]
            self.assertTrue(snaps, msgs)
            for key in ("health", "slots", "queue", "usage", "host", "nodes"):
                self.assertIn(key, snaps[0])
            self.assertEqual(snaps[0]["health"]["version"], VERSION)
            health = snaps[0]["health"]
            for key in ("slots", "queued", "running", "idle_timeout_s", "nodes"):
                self.assertIn(key, health)
            self.assertEqual(health["running"], 0)
            self.assertEqual(health["nodes"], 0)
            # Issue #33: the snapshot carries the node-view topology. With no
            # remote nodes configured there is only the host summary and an
            # empty worker list; the host reports its own slot rollup.
            host = snaps[0]["host"]
            for key in ("name", "role", "state", "url", "slots", "memory_gib",
                        "max_concurrency", "in_flight", "models", "admin_auth",
                        "discovery_mode"):
                self.assertIn(key, host)
            self.assertEqual(host["role"], "host")
            self.assertEqual(host["slots"], ["slot1"])
            self.assertFalse(host["admin_auth"])
            self.assertEqual(snaps[0]["nodes"], [])
            status, _, body = http_request("http://127.0.0.1:%d/dashboard" % gw.port)
            self.assertEqual(status, 200)
            self.assertIn(b"/dashboard/ws", body)
        finally:
            gw.stop()

    def test_usage_change_is_pushed(self):
        gw = Gateway()
        try:
            with WsSession(gw.port) as ws:
                req = urllib.request.Request("http://127.0.0.1:%d/admin/usage/skip" % gw.port,
                                             data=json.dumps({"reason": "test"}).encode(),
                                             headers={"Content-Type": "application/json"}, method="POST")
                urllib.request.urlopen(req, timeout=5).close()
                time.sleep(2.0)
            snaps = [m for m in ws.frames if m.get("type") == "snapshot"]
            self.assertGreaterEqual(len(snaps), 2, ws.frames)
            self.assertNotEqual(snaps[0]["usage"], snaps[-1]["usage"])
        finally:
            gw.stop()

    def test_token_required_when_configured(self):
        gw = Gateway(token="s3cret-test-token")
        try:
            bad = ws_collect(gw.port, "wrong", 3000)
            self.assertFalse([m for m in bad if m.get("type") == "snapshot"], bad)
            self.assertTrue([m for m in bad if m.get("error") == "unauthorized"], bad)
            none = ws_collect(gw.port, None, 6500)
            self.assertFalse([m for m in none if m.get("type") == "snapshot"], none)
            good = ws_collect(gw.port, "s3cret-test-token", 2500)
            self.assertTrue([m for m in good if m.get("type") == "snapshot"], good)
        finally:
            gw.stop()

    def test_plain_get_is_not_upgraded(self):
        gw = Gateway()
        try:
            status, _, _ = http_request("http://127.0.0.1:%d/dashboard/ws" % gw.port)
            self.assertEqual(status, 400)
        finally:
            gw.stop()


if __name__ == "__main__":
    unittest.main()