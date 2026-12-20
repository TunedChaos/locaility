# tests/test_node_failover_live.py
"""Live-gateway node failover tests (issue #2).

Starts the real Python backup gateway as a subprocess with a written
config and uses tests/fake_backend.py as the fake worker nodes, covering
the live half of docs/distributed.md section 7: probe-driven down and
recovery on /admin/nodes, the dashboard WebSocket nodes snapshot
transitions, the node_unavailable fast-fail when a model only fits on a
down node, pre-header failover to a healthy sibling with the
X-LOCAILITY-Failover header, and mid-stream dropout reported as an SSE
error event. The in-process layers live in tests/test_node_failover.py.

Dead-node fixture: a FakeBackend started and immediately stopped, so its
port refuses connections instantly (an unroutable documentation address
can hang past the probe timeout instead). Recovery rewrites the config
file on disk; the node health loop re-reads it every cycle, so no
restart or /admin/reload is needed.

Run with:  python3 -m unittest tests/test_node_failover_live.py -v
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
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
SRC_DIR = str(REPO_ROOT / "src")
for _p in (str(REPO_ROOT), SRC_DIR):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from tests.fake_backend import FakeBackend  # noqa: E402
from tests.test_gateway_http import free_port, http_request  # noqa: E402

NODE = shutil.which("node")


class _LiveGateway:
    """The Python backup gateway on a free port, driven by a config file on
    disk. rewrite() replaces the file; the node health loop re-reads it
    every cycle, so node url and list changes take effect without a
    restart."""

    def __init__(self, cfg):
        self.tmp = tempfile.mkdtemp(prefix="locaility-live-failover-")
        self.port = free_port()
        self.config_path = os.path.join(self.tmp, "config.json")
        self.state_dir = os.path.join(self.tmp, "state")
        self._write(cfg)
        env = dict(os.environ)
        env["PYTHONPATH"] = SRC_DIR + os.pathsep + env.get("PYTHONPATH", "")
        env["LOCAILITY_STATE"] = self.state_dir
        env.pop("LOCAILITY_ADMIN_TOKEN", None)  # admin stays open on loopback
        self.proc = subprocess.Popen(
            [sys.executable, "-m", "locaility.gateway",
             "--config", self.config_path, "--state-dir", self.state_dir],
            cwd=str(REPO_ROOT), env=env,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.base_url = "http://127.0.0.1:%d" % self.port
        self._wait_healthy()

    def _write(self, cfg):
        cfg = dict(cfg)
        gateway = dict(cfg.get("gateway") or {})
        gateway.setdefault("port", self.port)
        cfg["gateway"] = gateway
        cfg.setdefault("runtime", "static")
        with open(self.config_path, "w", encoding="utf-8") as fh:
            json.dump(cfg, fh)

    def rewrite(self, cfg):
        self._write(cfg)

    def _wait_healthy(self):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError("gateway exited early")
            try:
                if http_request(self.base_url + "/health", timeout=1)[0] == 200:
                    return
            except OSError:
                pass
            time.sleep(0.1)
        raise RuntimeError("gateway not healthy within 10s")

    def nodes(self):
        status, _, body = http_request(self.base_url + "/admin/nodes")
        if status != 200:
            raise AssertionError("/admin/nodes returned %d" % status)
        return {entry["name"]: entry for entry in json.loads(body)["nodes"]}

    def wait_node_state(self, name, state, timeout=10.0):
        """Poll /admin/nodes until the node reaches `state`; return its entry."""
        deadline = time.monotonic() + timeout
        last = None
        while time.monotonic() < deadline:
            last = self.nodes().get(name)
            if last is not None and last["state"] == state:
                return last
            time.sleep(0.1)
        raise AssertionError(
            "node %r never reached %r (last entry: %r)" % (name, state, last))

    def chat(self, model, content, stream=False, timeout=20):
        body = {"model": model, "messages": [{"role": "user", "content": content}]}
        if stream:
            body["stream"] = True
        return http_request(self.base_url + "/v1/chat/completions",
                            method="POST", body=body, timeout=timeout)

    def stop(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        shutil.rmtree(self.tmp, ignore_errors=True)


def _dead_node_url():
    """A FakeBackend started and immediately stopped: its port refuses
    connections at once, so health probes fail instantly."""
    dead = FakeBackend().start()
    dead.stop()
    return dead.url


def _dead_node_cfg():
    """Probe-driven config: one remote node on a dead fake backend, fast
    polling, threshold 2."""
    return {
        "nodes": {"worker-a": {"url": _dead_node_url()}},
        "slots": [{"name": "slot1", "node": "worker-a", "memory_gib": 10}],
        "models": {"m": {"memory_gib": 8, "url": "http://127.0.0.1:9"}},
        "gateway": {"node_health_interval_s": 0.3,
                    "node_health_timeout_s": 1.0,
                    "node_failure_threshold": 2},
    }


class LiveNodeFailoverTests(unittest.TestCase):
    """The docs/distributed.md section 7 coverage list against a live
    gateway and fake workers."""

    # -- probe-driven health -------------------------------------------------

    def test_probe_threshold_down_and_recovery_admin_nodes(self):
        cfg = _dead_node_cfg()
        gw = _LiveGateway(cfg)
        try:
            node = gw.wait_node_state("worker-a", "down")
            # threshold 2: two consecutive failed probes before the drop
            self.assertGreaterEqual(node["consecutive_failures"], 2)
            self.assertTrue(node["down_since"])
            self.assertTrue(node["last_error"])
            # Recovery: point the node at a live fake backend by rewriting
            # the config file. The loop re-reads it next cycle (the
            # snapshot url stays stale, so assert state transitions only).
            live = FakeBackend().start()
            try:
                cfg["nodes"]["worker-a"]["url"] = live.url
                gw.rewrite(cfg)
                node = gw.wait_node_state("worker-a", "healthy")
                self.assertEqual(node["consecutive_failures"], 0)
                self.assertIsNone(node["down_since"])
                self.assertIsNone(node["last_error"])
            finally:
                live.stop()
        finally:
            gw.stop()

    @unittest.skipUnless(NODE, "node is required for the WebSocket client")
    def test_ws_nodes_snapshot_transitions(self):
        cfg = _dead_node_cfg()
        gw = _LiveGateway(cfg)
        frames = []
        ready_file = os.path.join(gw.tmp, "ws_ready")

        def collect():
            env = dict(os.environ, WS_READY_FILE=ready_file)
            args = [NODE, str(REPO_ROOT / "tests" / "ws_client.mjs"),
                    "ws://127.0.0.1:%d/dashboard/ws" % gw.port, "", "9000"]
            out = subprocess.run(args, capture_output=True, text=True,
                                 timeout=30, env=env)
            frames.extend(json.loads(out.stdout or "[]"))

        thread = threading.Thread(target=collect)
        thread.start()
        live = None
        try:
            # Wait for the WebSocket client to connect and receive its initial frame
            # before driving transitions, so slow process launch on CI never misses
            # the down state.
            deadline = time.monotonic() + 10.0
            while time.monotonic() < deadline and not os.path.exists(ready_file):
                time.sleep(0.05)
            gw.wait_node_state("worker-a", "down")
            # Hold the down state past one 1s WS check so its frame lands.
            time.sleep(2.0)
            live = FakeBackend().start()
            cfg["nodes"]["worker-a"]["url"] = live.url
            gw.rewrite(cfg)
            gw.wait_node_state("worker-a", "healthy")
            time.sleep(2.0)  # let the WS loop push the recovered snapshot
        finally:
            # Join the collector while the live backend is still up: the fast
            # probes would otherwise re-mark the node down and push a trailing
            # 'down' snapshot after the recovery frame.
            thread.join(timeout=35)
            if live is not None:
                live.stop()
            gw.stop()

        states = []
        for frame in frames:
            if frame.get("type") != "snapshot":
                continue
            for entry in frame.get("nodes") or []:
                if entry.get("name") == "worker-a":
                    states.append(entry["state"])
        self.assertIn("down", states)
        self.assertIn("healthy", states)
        self.assertEqual(states[-1], "healthy")  # ended recovered

    # -- fast-fail ------------------------------------------------------------

    def test_node_unavailable_fast_fail_when_only_fits_on_down_node(self):
        # The model only fits on the down node's slot. The long queue
        # timeout proves the request fast-fails instead of queueing behind
        # the dead node until the timeout.
        cfg = {
            "nodes": {"worker-a": {"url": _dead_node_url()}},
            "slots": [{"name": "slot1", "node": "worker-a", "memory_gib": 96}],
            "models": {"big": {"memory_gib": 90, "url": "http://127.0.0.1:9"}},
            "gateway": {"node_health_interval_s": 0.3,
                        "node_health_timeout_s": 1.0,
                        "node_failure_threshold": 1,
                        "queue_timeout_s": 30},
        }
        gw = _LiveGateway(cfg)
        try:
            gw.wait_node_state("worker-a", "down")
            start = time.monotonic()
            status, _, body = gw.chat("big", "hi", timeout=10)
            elapsed = time.monotonic() - start
            payload = json.loads(body)
            self.assertEqual(status, 503)
            self.assertEqual(payload["error"]["code"], "node_unavailable")
            self.assertEqual(payload["error"]["type"], "server_error")
            self.assertLess(elapsed, 5.0)  # fast-fail, not a 30s queue wait
        finally:
            gw.stop()

    # -- failover -------------------------------------------------------------

    def test_preheader_failover_to_healthy_sibling_header(self):
        # Both nodes point at one live fake backend: probes keep both
        # healthy, and the injection budget drops only the first chat POST
        # (probes are GETs, so they never consume it). Equal slot memory
        # resolves to slot1 (config order), which fails pre-header; the
        # retry excludes it and its down node, landing on slot2.
        backend = FakeBackend().start()
        cfg = {
            "nodes": {"worker-a": {"url": backend.url},
                      "worker-b": {"url": backend.url}},
            "slots": [{"name": "slot1", "node": "worker-a", "memory_gib": 40},
                      {"name": "slot2", "node": "worker-b", "memory_gib": 40}],
            "models": {"m": {"memory_gib": 8, "url": backend.url}},
            # Long probe interval: the startup probe registers both nodes
            # healthy and no re-probe races the injected failure.
            "gateway": {"node_health_interval_s": 30.0},
        }
        gw = _LiveGateway(cfg)
        try:
            backend.fail_first_post(1)
            status, headers, body = gw.chat("m", "hello")
            self.assertEqual(status, 200)
            self.assertEqual(headers.get("X-LOCAILITY-Failover"),
                             "slot1->slot2")
            self.assertEqual(headers.get("X-LOCAILITY-Slot"), "slot2")
            self.assertIn(b"echo:", body)  # the sibling served the request
        finally:
            backend.stop()
            gw.stop()

    def test_midstream_dropout_sse_error_event(self):
        # One slot on a remote node; the backend sends the 200 header and
        # first SSE chunk, then resets mid-stream. The client keeps the 200
        # status and gets an SSE error event instead; the node is marked
        # down immediately (no probe wait).
        backend = FakeBackend().start()
        cfg = {
            "nodes": {"worker-a": {"url": backend.url}},
            "slots": [{"name": "slot1", "node": "worker-a", "memory_gib": 10,
                       "max_concurrency": 1}],
            "models": {"m": {"memory_gib": 8, "url": backend.url}},
            # Long interval: the startup probe registers the node healthy
            # and no re-probe marks it up again during the test.
            "gateway": {"node_health_interval_s": 30.0},
        }
        gw = _LiveGateway(cfg)
        try:
            backend.fail_next_stream(1)
            status, _, body = gw.chat("m", "hello", stream=True, timeout=15)
            self.assertEqual(status, 200)  # headers were already sent
            text = body.decode("utf-8")
            self.assertIn("dropped mid-stream", text)
            self.assertIn("worker-a", text)
            error = None
            for line in text.splitlines():
                if not line.startswith("data:"):
                    continue
                payload = json.loads(line[len("data:"):].strip())
                if isinstance(payload.get("error"), dict):
                    error = payload["error"]
                    break
            self.assertIsNotNone(error, "no SSE error event in %r" % text)
            self.assertEqual(error["code"], "node_unavailable")
            self.assertEqual(error["type"], "server_error")
            # The dropout proves the node unreachable: marked down at once.
            node = gw.wait_node_state("worker-a", "down")
            self.assertTrue(node["down_since"])
        finally:
            backend.stop()
            gw.stop()


if __name__ == "__main__":
    unittest.main()