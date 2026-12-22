# tests/test_events_http.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""HTTP event surface tests (issue #34, Pass B1b): GET /events/wait (immediate,
reactive wake, timeout), GET /events SSE with Last-Event-ID replay and live
streaming, /admin/webhooks CRUD, POST /admin/nodes/events worker intake, and
the node agent's --coordinator-event-url flag. One shared loopback gateway;
non-loopback URLs use TEST-NET addresses that are never routable."""

import json
import os
import shlex
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any, Dict, List, Optional

SRC_DIR = str(Path(__file__).resolve().parents[1] / "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

REPO_ROOT = Path(__file__).resolve().parents[1]

from tests.fake_backend import FakeBackend  # noqa: E402
from locaility import node_agent  # noqa: E402

NON_LOOPBACK = "http://198.51.100.10/hook"  # TEST-NET-2, never routable
COORD_URL = "http://198.51.100.20:9100"  # TEST-NET-2 coordinator, never routable

# Shared gateway state, filled by setUpModule.
_GW: Dict[str, Any] = {}


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def http_request(url, method="GET", body=None, headers=None, timeout=10):
    """Return (status, headers, body_bytes). HTTPError bodies are read."""
    data = None
    req_headers = dict(headers or {})
    req_headers.setdefault("Connection", "close")
    if body is not None:
        data = body if isinstance(body, bytes) else json.dumps(body).encode("utf-8")
        req_headers.setdefault("Content-Type", "application/json")
    for attempt in range(3):
        req = urllib.request.Request(url, data=data, headers=req_headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                return resp.status, resp.headers, resp.read()
        except urllib.error.HTTPError as exc:
            body = exc.read()
            exc.close()
            return exc.code, exc.headers, body
        except (ConnectionResetError, ConnectionAbortedError):
            if attempt < 2:
                time.sleep(0.05 * (attempt + 1))
                continue
            raise


def _wait_until(predicate, timeout=5.0, interval=0.05) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(interval)
    return bool(predicate())


def _sse_read_frames(sock, count=1, timeout=5.0) -> List[str]:
    """Read up to `count` complete SSE frames (header block skipped)."""
    sock.settimeout(timeout)
    buf = b""
    frames: List[str] = []
    deadline = time.monotonic() + timeout
    while len(frames) < count and time.monotonic() < deadline:
        try:
            chunk = sock.recv(4096)
        except socket.timeout:
            break
        if not chunk:
            break
        buf += chunk
        if not frames and b"\r\n\r\n" in buf:
            buf = buf.split(b"\r\n\r\n", 1)[1]
        while b"\n\n" in buf:
            raw, buf = buf.split(b"\n\n", 1)
            frames.append(raw.decode("utf-8"))
    return frames


def _sse_fields(frame: str) -> Dict[str, str]:
    """Parse an SSE frame into its id/event/data fields."""
    fields: Dict[str, str] = {}
    for line in frame.splitlines():
        for prefix in ("id: ", "event: ", "data: "):
            if line.startswith(prefix):
                fields[prefix[:-2]] = line[len(prefix):]
    return fields


def setUpModule():
    fake = FakeBackend().start()
    port = free_port()
    tmp = tempfile.mkdtemp(prefix="locaility-events-http-")
    config_path = os.path.join(tmp, "config.json")
    state_dir = os.path.join(tmp, "state")
    cfg = {
        "runtime": "static",
        "gateway": {"port": port, "queue_timeout_s": 2, "max_queue": 3},
        "slots": [{
            "name": "slot1", "role": "general", "memory_gib": 10,
            "max_concurrency": 1, "tensor_parallel_size": 1,
        }],
        "models": {
            "alpha": {"memory_gib": 8, "url": fake.url, "load_delay_ms": 200},
            "beta": {"memory_gib": 8, "url": fake.url, "load_delay_ms": 200},
        },
    }
    with open(config_path, "w", encoding="utf-8") as fh:
        json.dump(cfg, fh)

    env = dict(os.environ)
    env["PYTHONPATH"] = SRC_DIR + os.pathsep + env.get("PYTHONPATH", "")
    env["LOCAILITY_STATE"] = state_dir
    cmd_env = os.environ.get("LOCAILITY_GATEWAY_CMD")
    if cmd_env:
        cmd = shlex.split(cmd_env.format(config=config_path, state=state_dir),
                          posix=sys.platform != "win32")
    else:
        cmd = [sys.executable, "-m", "locaility.gateway",
               "--config", config_path, "--state-dir", state_dir]
    proc = subprocess.Popen(cmd, cwd=str(REPO_ROOT), env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            text=True)
    _GW.update(fake=fake, port=port, tmp=tmp, proc=proc,
               base_url="http://127.0.0.1:%d" % port)
    deadline = time.monotonic() + 10
    last = None
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            out = proc.stdout.read() if proc.stdout else ""
            raise RuntimeError("gateway exited early:\n%s" % out)
        try:
            status, _, _ = http_request(_GW["base_url"] + "/health", timeout=1)
            if status == 200:
                break
            last = "status %s" % status
        except OSError as exc:
            last = str(exc)
        time.sleep(0.1)
    else:
        raise RuntimeError("gateway not healthy within 10s (last: %s)" % last)


def tearDownModule():
    proc = _GW.get("proc")
    if proc is not None and proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=5)
    if proc is not None and proc.stdout is not None:
        proc.stdout.close()
    _GW["fake"].stop()
    shutil.rmtree(_GW.get("tmp", ""), ignore_errors=True)


class EventsHTTPTests(unittest.TestCase):
    """All HTTP tests share the module-level loopback gateway."""

    def setUp(self):
        # Reset slot state so tests are independent of order.
        self.post("/admin/unload", body={"all": True})

    def url(self, path):
        return _GW["base_url"] + path

    def get(self, path, **kwargs):
        return http_request(self.url(path), **kwargs)

    def post(self, path, body=None, **kwargs):
        return http_request(self.url(path), method="POST", body=body, **kwargs)

    def delete(self, path, **kwargs):
        return http_request(self.url(path), method="DELETE", **kwargs)

    def connect_sse(self, query="", extra_headers=""):
        sock = socket.create_connection(("127.0.0.1", _GW["port"]), timeout=5)
        lines = ["GET /events%s HTTP/1.1" % query,
                 "Host: 127.0.0.1:%d" % _GW["port"]]
        lines.extend(h for h in extra_headers.split("\r\n") if h)
        request = "\r\n".join(lines) + "\r\n\r\n"
        sock.sendall(request.encode("ascii"))
        return sock

    # -- /events/wait --------------------------------------------------------

    def test_wait_immediate_ring_match(self):
        status, _, _ = self.post("/admin/load", body={"model": "alpha"})
        self.assertEqual(status, 200)
        status, _, _ = self.post("/admin/unload", body={"all": True})
        self.assertEqual(status, 200)  # slot.open is now in the ring
        status, _, body = self.get("/events/wait?types=slot.open")
        self.assertEqual(status, 200)
        payload = json.loads(body)
        self.assertTrue(payload["matched"])
        self.assertTrue(payload["immediate"])
        self.assertEqual(payload["event"]["type"], "slot.open")
        # Default types (slot.open,slot.idle,queue.drained) also match at once.
        status, _, body = self.get("/events/wait")
        payload = json.loads(body)
        self.assertEqual(status, 200)
        self.assertTrue(payload["matched"])
        self.assertIn(payload["event"]["type"],
                      ("slot.open", "slot.idle", "queue.drained"))

    def test_wait_reactive_wake_on_task_completed(self):
        result: Dict[str, Any] = {}

        def wait_call():
            status, _, body = self.get(
                "/events/wait?types=task.completed&immediate=false&timeout_s=5")
            result["status"] = status
            result["payload"] = json.loads(body)

        thread = threading.Thread(target=wait_call, daemon=True)
        thread.start()
        time.sleep(0.3)  # let the long-poll reach bus.wait_for
        # task.completed only fires for requests carrying X-LOCAILITY-Task.
        status, _, _ = self.post("/v1/chat/completions", body={
            "model": "alpha",
            "messages": [{"role": "user", "content": "hi"}],
        }, headers={"X-LOCAILITY-Task": "evt-http-reactive"})
        self.assertEqual(status, 200)
        thread.join(timeout=8)
        self.assertFalse(thread.is_alive(), "wait call never returned")
        payload = result["payload"]
        self.assertTrue(payload["matched"])
        self.assertFalse(payload["immediate"])
        self.assertEqual(payload["event"]["type"], "task.completed")

    def test_wait_timeout_and_clamp(self):
        started = time.monotonic()
        status, _, body = self.get(
            "/events/wait?types=task.completed&immediate=false&timeout_s=1")
        elapsed = time.monotonic() - started
        self.assertEqual(status, 200)
        payload = json.loads(body)
        self.assertFalse(payload["matched"])
        self.assertTrue(payload["timeout"])
        self.assertGreaterEqual(elapsed, 0.9)
        self.assertLess(elapsed, 4.0)
        # Negative timeouts clamp to 0: answered immediately, no wait.
        started = time.monotonic()
        status, _, body = self.get(
            "/events/wait?types=task.completed&immediate=false&timeout_s=-5")
        self.assertEqual(status, 200)
        self.assertFalse(json.loads(body)["matched"])
        self.assertLess(time.monotonic() - started, 0.5)

    # -- /events SSE ---------------------------------------------------------

    def test_sse_replay_last_event_id(self):
        self.post("/admin/load", body={"model": "alpha"})
        self.post("/admin/unload", body={"all": True})
        sock = self.connect_sse(
            query="?types=slot.open",
            extra_headers="Last-Event-ID: 0\r\nAccept: text/event-stream")
        try:
            frames = _sse_read_frames(sock, count=1, timeout=5)
        finally:
            sock.close()
        self.assertTrue(frames, "no SSE frame replayed")
        fields = _sse_fields(frames[0])
        self.assertEqual(fields.get("event"), "slot.open")
        event = json.loads(fields["data"])
        self.assertEqual(event["type"], "slot.open")
        self.assertGreaterEqual(int(fields["id"]), 1)

    def test_sse_live_stream(self):
        sock = self.connect_sse()
        try:
            time.sleep(0.2)  # let the handler subscribe before events flow
            self.post("/admin/load", body={"model": "beta"})
            frames = _sse_read_frames(sock, count=4, timeout=8)
        finally:
            self.post("/admin/unload", body={"all": True})
            sock.close()
        types = [_sse_fields(frame).get("event") for frame in frames]
        self.assertTrue(types, "no live SSE frames received")
        self.assertTrue(any(str(t or "").startswith("slot.") for t in types),
                        "no slot.* event streamed live: %r" % types)

    # -- /admin/webhooks CRUD -------------------------------------------------

    def test_webhooks_crud(self):
        hook_url = "http://127.0.0.1:%d/hook" % _GW["port"]
        status, _, body = self.post("/admin/webhooks", body={
            "id": "test-hook", "url": hook_url, "events": ["slot.open"],
        })
        self.assertEqual(status, 201)
        self.assertEqual(json.loads(body)["webhook"]["id"], "test-hook")
        status, _, body = self.get("/admin/webhooks")
        self.assertEqual(status, 200)
        hooks = json.loads(body)["webhooks"]
        self.assertIn("test-hook", [hook["id"] for hook in hooks])
        status, _, body = self.delete("/admin/webhooks/test-hook")
        self.assertEqual(status, 200)
        self.assertTrue(json.loads(body)["removed"])
        status, _, _ = self.delete("/admin/webhooks/test-hook")
        self.assertEqual(status, 404)

    def test_webhooks_reject_plaintext_non_loopback(self):
        status, _, body = self.post("/admin/webhooks", body={
            "id": "bad-hook", "url": NON_LOOPBACK, "events": ["slot.open"],
        })
        self.assertEqual(status, 400)
        self.assertIn("plaintext", json.loads(body)["error"]["message"].lower())
        # Missing id is rejected too, and the bad hook was never registered.
        status, _, _ = self.post("/admin/webhooks", body={"url": NON_LOOPBACK})
        self.assertEqual(status, 400)
        status, _, body = self.get("/admin/webhooks")
        self.assertNotIn("bad-hook", [h["id"] for h in json.loads(body)["webhooks"]])

    # -- /admin/nodes/events intake -------------------------------------------

    def test_node_events_intake_draining_marks_down(self):
        status, _, body = self.post("/admin/nodes/events", body={
            "node": "worker1", "type": "node.draining", "reason": "bye",
        })
        self.assertEqual(status, 200)
        self.assertTrue(json.loads(body)["accepted"])
        status, _, body = self.get("/events/wait?types=node.down&immediate=true")
        self.assertEqual(status, 200)
        payload = json.loads(body)
        self.assertTrue(payload["matched"])
        event = payload["event"]
        self.assertEqual(event["node"], "worker1")
        self.assertEqual(event["detail"]["reported"], "node.draining")

    def test_node_events_intake_ready_marks_up(self):
        status, _, body = self.post("/admin/nodes/events", body={
            "node": "worker2", "type": "node.ready",
        })
        self.assertEqual(status, 200)
        self.assertTrue(json.loads(body)["accepted"])
        status, _, body = self.get("/events/wait?types=node.up&immediate=true")
        payload = json.loads(body)
        self.assertTrue(payload["matched"])
        self.assertEqual(payload["event"]["node"], "worker2")
        self.assertEqual(payload["event"]["detail"]["reported"], "node.ready")

    def test_node_events_intake_validation(self):
        status, _, _ = self.post("/admin/nodes/events", body={"type": "node.ready"})
        self.assertEqual(status, 400)  # no node
        status, _, _ = self.post("/admin/nodes/events", body={"node": "worker3"})
        self.assertEqual(status, 400)  # no type
        status, _, body = self.post("/admin/nodes/events", body={
            "node": "worker3", "type": "slot.open", "slot": "s1",
        })
        self.assertEqual(status, 200)  # worker slot.* forward accepted
        self.assertEqual(json.loads(body)["type"], "slot.open")
        status, _, _ = self.post("/admin/nodes/events", body={
            "node": "worker3", "type": "bogus.type",
        })
        self.assertEqual(status, 400)  # unsupported type


class NodeAgentCLITests(unittest.TestCase):
    """The worker event push URL is a plain CLI flag (no server needed)."""

    def test_coordinator_event_url_flag(self):
        args = node_agent.build_parser().parse_args(
            ["--coordinator-event-url", COORD_URL])
        self.assertEqual(args.coordinator_event_url, COORD_URL)

    def test_coordinator_event_url_default_empty(self):
        args = node_agent.build_parser().parse_args([])
        self.assertEqual(args.coordinator_event_url, "")

    def test_allow_plaintext_flag(self):
        # Default: off, independently of the auth opt-out.
        args = node_agent.build_parser().parse_args([])
        self.assertFalse(args.allow_plaintext)
        self.assertFalse(args.allow_insecure_lan)
        # The flag flips only allow_plaintext.
        args = node_agent.build_parser().parse_args(["--allow-plaintext"])
        self.assertTrue(args.allow_plaintext)
        self.assertFalse(args.allow_insecure_lan)
        # The two flags combine without interfering.
        args = node_agent.build_parser().parse_args(
            ["--allow-plaintext", "--allow-insecure-lan"])
        self.assertTrue(args.allow_plaintext)
        self.assertTrue(args.allow_insecure_lan)


if __name__ == "__main__":
    unittest.main()