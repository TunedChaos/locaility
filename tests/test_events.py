# tests/test_events.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Event bus tests (issue #34): ring/replay, filters, webhook registry and
dispatch, one-shot callbacks, worker push, unix socket NDJSON stream."""

import json
import os
import socket
import stat
import sys
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Dict, List

SRC_DIR = str(Path(__file__).resolve().parents[1] / "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from locaility import events as ev, node_transport as nt  # noqa: E402

TEST_TOKEN_ENV = "LOCAILITY_TEST_EVENTS_TOKEN"
TEST_SIGN_ENV = "LOCAILITY_TEST_EVENTS_SIGN"
TEST_KEY = "events-test-key"
NON_LOOPBACK = "http://198.51.100.10/hook"  # TEST-NET-2, never routable


def _wait_until(predicate, timeout=5.0, interval=0.05) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(interval)
    return bool(predicate())


class _CaptureHandler(BaseHTTPRequestHandler):
    """Records each POST (command, path, headers, body) and replies 200."""

    def do_POST(self):
        length = int(self.headers.get("Content-Length", 0) or 0)
        body = self.rfile.read(length)
        self.server.received.append((self.command, self.path, self.headers, body))
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", "2")
        self.end_headers()
        self.wfile.write(b"{}")

    def log_message(self, *args):
        pass  # keep test output clean


def _start_capture():
    server = ThreadingHTTPServer(("127.0.0.1", 0), _CaptureHandler)
    server.received = []  # type: ignore[attr-defined]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, thread


def _stop_capture(server, thread) -> None:
    server.shutdown()
    server.server_close()
    thread.join(timeout=5)


def _url(server, path="/hook") -> str:
    return "http://127.0.0.1:%d%s" % (server.server_address[1], path)


def _sig_valid(headers, body: bytes, path: str, key: str = TEST_KEY) -> bool:
    """Recompute the HMAC-SHA256 signature and compare to the v1= header."""
    ts = nt.header_get(headers, nt.HEADER_TIMESTAMP)
    nonce = nt.header_get(headers, nt.HEADER_NONCE)
    sig = nt.header_get(headers, nt.HEADER_SIGNATURE)
    if ts is None or nonce is None or sig is None:
        return False
    canonical = nt.canonical_request("POST", path, ts, nonce, body)
    want = nt.hmac_sha256(key.encode("utf-8"), canonical.encode("utf-8")).hex()
    return sig == nt.SIGNATURE_PREFIX + want


class EventBusTests(unittest.TestCase):
    def test_monotonic_seq_and_schema(self):
        bus = ev.EventBus()
        e1 = bus.emit("slot.open", slot="0")
        e2 = bus.emit("task.completed", task_id="t9", request_id="r9")
        self.assertEqual([e1["seq"], e2["seq"]], [1, 2])
        self.assertEqual(bus.latest_seq(), 2)
        for key in ("ts", "type", "slot", "node", "model", "free_slots",
                    "queued", "detail"):
            self.assertIn(key, e1)
        self.assertIn("task_id", e2)
        self.assertIn("request_id", e2)
        self.assertNotIn("task_id", e1)  # present only when non-empty

    def test_ring_cap_and_replay_since(self):
        bus = ev.EventBus()
        for i in range(ev.EVENT_CAP + 40):
            bus.emit("slot.open", slot=str(i))
        self.assertEqual(bus.latest_seq(), ev.EVENT_CAP + 40)
        ring = bus.replay_since(0, ev.EventFilter())
        self.assertEqual(len(ring), ev.EVENT_CAP)
        self.assertEqual(ring[0]["seq"], 41)  # oldest kept event
        tail = bus.replay_since(ev.EVENT_CAP + 38, ev.EventFilter())
        self.assertEqual(
            [e["seq"] for e in tail], [ev.EVENT_CAP + 39, ev.EVENT_CAP + 40]
        )

    def test_filter_aliases_and_wildcards(self):
        f = ev.EventFilter.from_query("open,idle,drained,done")
        self.assertEqual(sorted(f.types), sorted([
            "slot.open", "slot.idle", "queue.drained",
            "task.completed", "task.failed"]))
        self.assertTrue(f.matches({"type": "slot.open"}))
        self.assertTrue(f.matches({"type": "task.failed"}))
        self.assertFalse(f.matches({"type": "node.ready"}))
        slot = ev.EventFilter(types=["slot.*"])
        self.assertTrue(slot.matches({"type": "slot.loading"}))
        self.assertFalse(slot.matches({"type": "task.started"}))
        self.assertTrue(ev.EventFilter(types=["task.*"]).matches({"type": "task.hold.released"}))

    def test_filter_task_id_and_dimensions(self):
        f = ev.EventFilter(types=["task.completed"], task_id="t7", slot="2")
        self.assertTrue(f.matches(
            {"type": "task.completed", "task_id": "t7", "slot": "2"}))
        self.assertFalse(f.matches(
            {"type": "task.completed", "task_id": "t8", "slot": "2"}))
        self.assertFalse(f.matches(
            {"type": "task.completed", "task_id": "t7", "slot": "3"}))

    def test_wait_for_reactive_wake_and_timeout(self):
        bus = ev.EventBus()
        bus.emit("slot.open", slot="0")
        got = bus.wait_for(ev.EventFilter(types=["slot.*"]), since_seq=0,
                           timeout_s=0.5)
        self.assertIsNotNone(got)
        self.assertEqual(got["type"], "slot.open")
        # reactive wake: an event emitted after the call is delivered
        threading.Thread(
            target=lambda: (time.sleep(0.1), bus.emit("task.completed", task_id="x")),
            daemon=True).start()
        woke = bus.wait_for(ev.EventFilter.from_query("done"),
                            since_seq=bus.latest_seq(), timeout_s=3.0)
        self.assertIsNotNone(woke)
        self.assertEqual(woke["type"], "task.completed")
        # timeout returns None when nothing matches
        self.assertIsNone(bus.wait_for(ev.EventFilter(types=["gateway.ready"]),
                                       timeout_s=0.2))


class WebhookRegistryTests(unittest.TestCase):
    def test_plaintext_non_loopback_rejected_and_optin(self):
        reg = ev.WebhookRegistry()
        with self.assertRaises(ValueError):
            reg.add({"id": "h1", "url": NON_LOOPBACK})
        hook = reg.add({"id": "h2", "url": NON_LOOPBACK, "allow_plaintext": True})
        self.assertEqual(hook["url"], NON_LOOPBACK)
        self.assertEqual([h["id"] for h in reg.list_hooks()], ["h2"])

    def test_static_not_double_listed_when_runtime_shadows(self):
        reg = ev.WebhookRegistry([
            {"id": "s", "url": "https://example.com/a", "events": ["open"]}])
        reg.add({"id": "s", "url": "https://example.com/b", "events": ["idle"]})
        hooks = reg.list_hooks()
        self.assertEqual(len(hooks), 1)
        self.assertEqual(hooks[0]["url"], "https://example.com/b")

    def test_cooldown_coalescing(self):
        reg = ev.WebhookRegistry([{
            "id": "c", "url": "https://example.com/h",
            "events": ["open"], "cooldown_ms": 5000}])
        now = time.time()
        self.assertEqual(len(reg.matching_due({"type": "slot.open"}, now=now)), 1)
        self.assertEqual(len(reg.matching_due({"type": "slot.open"}, now=now + 1)), 0)
        self.assertEqual(len(reg.matching_due({"type": "slot.open"}, now=now + 6)), 1)

    def test_remove_static_and_runtime(self):
        reg = ev.WebhookRegistry([{"id": "s", "url": "https://example.com/a"}])
        reg.add({"id": "r", "url": "https://example.com/b"})
        self.assertTrue(reg.remove("r"))
        self.assertTrue(reg.remove("s"))
        self.assertFalse(reg.remove("nope"))
        self.assertEqual(reg.list_hooks(), [])


class _LoopbackSignedTests(unittest.TestCase):
    """Shared loopback capture server + signing env for delivery tests."""

    def setUp(self):
        os.environ[TEST_TOKEN_ENV] = TEST_KEY
        os.environ[TEST_SIGN_ENV] = TEST_KEY
        self.server, self.thread = _start_capture()

    def tearDown(self):
        _stop_capture(self.server, self.thread)
        os.environ.pop(TEST_TOKEN_ENV, None)
        os.environ.pop(TEST_SIGN_ENV, None)

    def _assert_signed_delivery(self, received, path="/hook"):
        self.assertGreaterEqual(len(received), 1)
        command, got_path, headers, body = received[0]
        self.assertEqual(command, "POST")
        self.assertEqual(got_path, path)
        self.assertTrue(_sig_valid(headers, body, path))
        return json.loads(body.decode("utf-8"))


class WebhookDispatcherTests(_LoopbackSignedTests):
    def test_delivers_signed_post_and_stops_cleanly(self):
        bus = ev.EventBus()
        reg = ev.WebhookRegistry([{
            "id": "hook", "url": _url(self.server), "events": ["open"],
            "token_env": TEST_TOKEN_ENV, "signing_key_env": TEST_SIGN_ENV}])
        dispatcher = ev.WebhookDispatcher(bus, reg)
        dispatcher.start()
        # re-emit until the dispatcher has subscribed, then delivery lands
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline and not self.server.received:
            bus.emit("slot.open", slot="0")
            time.sleep(0.1)
        payload = self._assert_signed_delivery(self.server.received)
        self.assertEqual(payload["type"], "slot.open")
        self.assertEqual(payload["slot"], "0")
        dispatcher.stop()
        dispatcher.join(timeout=5)
        self.assertFalse(dispatcher.is_alive())


class OneShotCallbackTests(_LoopbackSignedTests):
    def test_delivers_task_completed_and_rejects_non_loopback(self):
        event = {"seq": 1, "type": "task.completed", "task_id": "t1"}
        self.assertFalse(
            ev.dispatch_one_shot_callback(NON_LOOPBACK, event))
        self.assertTrue(ev.dispatch_one_shot_callback(
            _url(self.server), event,
            token_env=TEST_TOKEN_ENV, signing_key_env=TEST_SIGN_ENV))
        self.assertTrue(_wait_until(lambda: len(self.server.received) >= 1))
        payload = self._assert_signed_delivery(self.server.received)
        self.assertEqual(payload["type"], "task.completed")
        self.assertEqual(payload["task_id"], "t1")


class WorkerEventPusherTests(_LoopbackSignedTests):
    def test_forwards_node_ready_and_slot_open_signed(self):
        bus = ev.EventBus()
        pusher = ev.WorkerEventPusher(
            bus, _url(self.server), "node-1",
            token_env=TEST_TOKEN_ENV, signing_key_env=TEST_SIGN_ENV)
        pusher.start()
        # re-emit until the pusher has subscribed, then delivery lands
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline and len(self.server.received) < 2:
            bus.emit("node.ready", node="node-1")
            bus.emit("slot.open", slot="0")
            bus.emit("gateway.ready")  # not forwardable, must be skipped
            time.sleep(0.15)
        types = [json.loads(body.decode())["type"]
                 for _, _, _, body in self.server.received]
        self.assertIn("node.ready", types)
        self.assertIn("slot.open", types)
        self.assertNotIn("gateway.ready", types)
        for _, path, headers, body in self.server.received:
            self.assertTrue(_sig_valid(headers, body, path))
            stamped = json.loads(body.decode())
            self.assertEqual(stamped.get("node"), "node-1")
        pusher.stop()
        pusher.join(timeout=5)
        self.assertFalse(pusher.is_alive())


@unittest.skipUnless(hasattr(socket, "AF_UNIX"), "AF_UNIX unavailable")
class UnixEventSocketTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-events-")
        self.sock_path = os.path.join(self.tmp, "events.sock")
        self.bus = ev.EventBus()

    def tearDown(self):
        for name in os.listdir(self.tmp):
            try:
                os.unlink(os.path.join(self.tmp, name))
            except OSError:
                pass
        os.rmdir(self.tmp)

    def _connect(self, timeout=5.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if os.path.exists(self.sock_path):
                client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                try:
                    client.connect(self.sock_path)
                    return client
                except OSError:
                    client.close()
            time.sleep(0.05)
        self.assertTrue(os.path.exists(self.sock_path), "socket file never appeared")
        client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        client.connect(self.sock_path)
        return client

    def _read_lines(self, client, count, timeout=5.0) -> List[Dict[str, Any]]:
        client.settimeout(timeout)
        buf = b""
        lines: List[Dict[str, Any]] = []
        deadline = time.monotonic() + timeout
        while len(lines) < count and time.monotonic() < deadline:
            try:
                chunk = client.recv(4096)
            except socket.timeout:
                break
            if not chunk:
                break
            buf += chunk
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                if line.strip():
                    lines.append(json.loads(line.decode("utf-8")))
        return lines

    def test_perms_history_and_clean_stop(self):
        self.bus.emit("slot.open", slot="0")
        self.bus.emit("task.completed", task_id="t1")
        server = ev.UnixEventSocketServer(self.bus, self.sock_path)
        server.start()
        try:
            client = self._connect()  # waits for the socket file to appear
            self.assertEqual(stat.S_IMODE(os.stat(self.sock_path).st_mode), 0o600)
            lines = self._read_lines(client, 2)
            client.close()
            self.assertEqual([ln["type"] for ln in lines], ["slot.open", "task.completed"])
        finally:
            server.stop()
            server.join(timeout=5)
        self.assertFalse(server.is_alive())
        self.assertFalse(os.path.exists(self.sock_path))

    def test_filter_line_restricts_stream(self):
        self.bus.emit("slot.open", slot="0")
        self.bus.emit("task.completed", task_id="t1")
        server = ev.UnixEventSocketServer(self.bus, self.sock_path)
        server.start()
        try:
            client = self._connect()
            client.sendall(json.dumps({"types": "open"}).encode("utf-8") + b"\n")
            lines = self._read_lines(client, 1)
            client.close()
            self.assertEqual([ln["type"] for ln in lines], ["slot.open"])
        finally:
            server.stop()
            server.join(timeout=5)
        self.assertFalse(server.is_alive())


if __name__ == "__main__":
    unittest.main()