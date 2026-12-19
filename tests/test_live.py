# tests/test_live.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Live view tests (issue #17): the locaility.live tracker plus the Python
gateway's GET /admin/live endpoint and the /dashboard/ws live stream.

The unit tests mirror gateway/src/live.rs and gateway/src/config.rs one for
one; the e2e tests run the real gateway as a subprocess against
tests/fake_backend.py (black-box, same pattern as test_gateway_http.py).

Run with:  PYTHONPATH=src:. python3 -m pytest tests/test_live.py -q
"""

import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_gateway_http import REPO_ROOT, SRC_DIR, free_port, http_request  # noqa: E402

if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from locaility import live  # noqa: E402

from tests.fake_backend import FakeBackend  # noqa: E402

NODE = shutil.which("node")

# Models for the e2e gateways; enough distinct models for the 5-slot test.
MODELS = ("alpha", "beta", "gamma", "delta", "epsilon")


def ws_collect(port, token=None, wait_ms=2500):
    """Connect to /dashboard/ws with the Node test client and collect the
    messages it receives (same helper shape as test_dashboard_ws_py.py)."""
    args = [NODE, str(REPO_ROOT / "tests" / "ws_client.mjs"),
            "ws://127.0.0.1:%d/dashboard/ws" % port, token or "", str(wait_ms)]
    out = subprocess.run(args, capture_output=True, text=True,
                         timeout=wait_ms / 1000 + 15)
    return json.loads(out.stdout or "[]")


# ---------------------------------------------------------------------------
# Unit tests: locaility.live (mirrors gateway/src/live.rs tests)
# ---------------------------------------------------------------------------


class LiveUnitTests(unittest.TestCase):
    def test_bounded_truncation_keeps_tail_and_utf8(self):
        # Multibyte characters around the cut must not be split.
        s = "x" * (20 * 1024) + "é" * 1000
        kept = live.truncate_bounded(s, 1024, "tail")
        self.assertLessEqual(len(kept.encode("utf-8")), 1024)
        self.assertTrue(s.endswith(kept))
        self.assertTrue(all(c in "xé" for c in kept))
        head = live.truncate_bounded(s, 1024, "head")
        self.assertEqual(len(head.encode("utf-8")), 1024)
        self.assertEqual(head, s[:1024])
        # A cut inside a multibyte char backs off to the boundary.
        s2 = "é" * 600  # 1200 bytes
        kept2 = live.truncate_bounded(s2, 1001, "tail")
        self.assertLessEqual(len(kept2.encode("utf-8")), 1001)
        self.assertEqual(len(kept2.encode("utf-8")) % 2, 0)
        head2 = live.truncate_bounded(s2, 1001, "head")
        self.assertEqual(head2, "é" * 500)
        # Short strings pass through unchanged.
        self.assertEqual(live.truncate_bounded("abc", 16, "head"), "abc")

    def test_preview_trim_shows_start_and_end(self):
        short = "hello"
        self.assertEqual(live.preview_trim(short), short)
        long = "".join(chr(ord("a") + (i % 26)) for i in range(500))
        preview = live.preview_trim(long)
        self.assertTrue(preview.startswith(long[:live.PREVIEW_HEAD_CHARS]))
        self.assertTrue(preview.endswith(long[500 - live.PREVIEW_TAIL_CHARS:]))
        self.assertIn("trimmed", preview)
        self.assertLess(len(preview), len(long))

    def test_extracts_prompts_per_protocol(self):
        # OpenAI chat-completions.
        openai = (b'{"model":"m","messages":[{"role":"user","content":"hi there"},'
                  b'{"role":"user","content":[{"type":"text","text":"second block"}]}]}')
        self.assertEqual(live.extract_prompt_text(openai), "hi there\n\nsecond block")
        # Anthropic messages with a system prompt.
        anthropic = (b'{"model":"m","system":"be nice","messages":'
                     b'[{"role":"user","content":[{"type":"text","text":"question"}]}]}')
        text = live.extract_prompt_text(anthropic)
        self.assertIn("system: be nice", text)
        self.assertIn("question", text)
        # Ollama.
        self.assertEqual(live.extract_prompt_text(b'{"prompt":"count to three"}'),
                         "count to three")
        # Garbage and empty bodies never fail.
        self.assertEqual(live.extract_prompt_text(b"not json"), "")
        self.assertEqual(live.extract_prompt_text(b"[]"), "")
        self.assertEqual(live.extract_prompt_text(b'{"messages":[]}'), "")

    def test_extracts_deltas_per_protocol(self):
        # OpenAI SSE: content plus reasoning_content.
        sse = (
            'data: {"choices":[{"delta":{"reasoning_content":"think "}}]}\n\n'
            'data: {"choices":[{"delta":{"content":"ans"}}]}\n\n'
            "data: [DONE]\n\n"
        )
        self.assertEqual(live.extract_delta_text(sse), "think ans")
        # Anthropic content_block_delta.
        anth = b'{"type":"content_block_delta","index":0,"delta":{"text":"hello"}}'
        self.assertEqual(live.extract_delta_text(anth), "hello")
        anth_think = b'{"type":"content_block_delta","delta":{"thinking":"hmm"}}'
        self.assertEqual(live.extract_delta_text(anth_think), "hmm")
        # Ollama generate and chat shapes.
        self.assertEqual(live.extract_delta_text(b'{"response":"tok"}'), "tok")
        self.assertEqual(live.extract_delta_text(b'{"message":{"content":"tok"}}'), "tok")
        # JSONL with several lines, and unparseable input.
        jsonl = '{"response":"a"}\n{"response":"b"}\n'
        self.assertEqual(live.extract_delta_text(jsonl), "ab")
        self.assertEqual(live.extract_delta_text(b"garbage\n\xfe\xff"), "")
        # Chunks without text carry nothing.
        self.assertEqual(live.extract_delta_text(b'{"choices":[{"delta":{}}]}'), "")

    def test_extracts_final_text_per_protocol(self):
        # OpenAI chat-completions.
        chat = b'{"choices":[{"message":{"role":"assistant","content":"the answer"}}]}'
        self.assertEqual(live.extract_response_text(chat), "the answer")
        # OpenAI completions.
        comp = b'{"choices":[{"text":"plain text"}]}'
        self.assertEqual(live.extract_response_text(comp), "plain text")
        # Anthropic messages.
        anth = (b'{"content":[{"type":"text","text":"hello "},'
                b'{"type":"text","text":"world"}]}')
        self.assertEqual(live.extract_response_text(anth), "hello world")
        # Error and empty bodies carry no text.
        self.assertEqual(live.extract_response_text(b'{"error":{"message":"x"}}'), "")
        self.assertEqual(live.extract_response_text(b"garbage"), "")

    def test_live_allowed_matrix(self):
        self.assertTrue(live.is_live_allowed(True, True, False))
        self.assertTrue(live.is_live_allowed(True, False, True))
        self.assertTrue(live.is_live_allowed(True, True, True))
        self.assertFalse(live.is_live_allowed(False, True, True))
        self.assertFalse(live.is_live_allowed(True, False, False))
        self.assertFalse(live.is_live_allowed(False, False, False))

    def test_is_loopback_host(self):
        for host in ("localhost", "LOCALHOST", "LocalHost", " 127.0.0.1 ",
                     "127.0.0.1", "127.4.2.9", "::1"):
            self.assertTrue(live.is_loopback_host(host), host)
        for host in ("0.0.0.0", "192.0.2.10", "198.51.100.1", "",
                     "example.com", "not an ip"):
            self.assertFalse(live.is_loopback_host(host), host)

    def test_dashboard_live_content_defaults_by_host(self):
        # Missing host falls back to the Rust default of 127.0.0.1 (loopback).
        self.assertTrue(live.dashboard_live_content_enabled({}))
        self.assertTrue(live.dashboard_live_content_enabled({"gateway": {}}))
        # Loopback hosts default to enabled; network hosts default to off.
        for host, expected in [
            ("127.0.0.1", True),
            ("::1", True),
            ("localhost", True),
            ("LOCALHOST", True),
            ("127.4.2.9", True),
            ("0.0.0.0", False),
            ("192.0.2.10", False),
            ("", False),
        ]:
            cfg = {"gateway": {"host": host}}
            self.assertEqual(live.dashboard_live_content_enabled(cfg), expected,
                             "host %r default mismatch" % host)

    def test_dashboard_live_content_override(self):
        cfg = {"dashboard": {"live_content": False}, "gateway": {"host": "127.0.0.1"}}
        self.assertFalse(live.dashboard_live_content_enabled(cfg))
        cfg = {"dashboard": {"live_content": True}, "gateway": {"host": "0.0.0.0"}}
        self.assertTrue(live.dashboard_live_content_enabled(cfg))

    def test_slot_lifecycle_start_stream_finish_remove(self):
        tracker = live.LiveTracker()
        self.assertEqual(tracker.snapshot(), [])
        tracker.start_request(
            "qwen4", "qwen4-35b", task="task-1", step=2, steps_declared=5,
            round_num=1, prompt_text="the prompt",
        )
        snap = tracker.snapshot()
        self.assertEqual(len(snap), 1)
        self.assertEqual(snap[0]["slot"], "qwen4")
        self.assertEqual(snap[0]["model"], "qwen4-35b")
        self.assertEqual(snap[0]["task"], "task-1")
        self.assertEqual(snap[0]["step"], 2)
        self.assertEqual(snap[0]["steps_declared"], 5)
        self.assertEqual(snap[0]["round"], 1)
        self.assertEqual(snap[0]["prompt_preview"], "the prompt")
        self.assertEqual(snap[0]["prompt"], "the prompt")
        self.assertTrue(snap[0]["active"])

        tracker.append_output("qwen4", "hello ", 2)
        tracker.append_output("qwen4", "world", 1)
        snap = tracker.snapshot()
        self.assertEqual(snap[0]["output"], "hello world")
        self.assertEqual(snap[0]["tokens"], 3)

        # Finish with a final output replaces the streamed text and idles;
        # finished slots leave the snapshot.
        tracker.finish_request("qwen4", "final answer")
        # A finished non-streamed request stays visible (marked done) for a
        # short grace period so its final output can be read.
        snap = tracker.snapshot()
        self.assertEqual(len(snap), 1)
        self.assertTrue(snap[0]["done"])
        self.assertEqual(snap[0]["output"], "final answer")
        tracker.remove_slot("qwen4")
        self.assertEqual(tracker.snapshot(), [], "removed slots leave the snapshot")

        # A finished slot stays in the map until removed; removal notifies.
        tracker.start_request("qwen4", "qwen4-35b", prompt_text="again")
        tracker.finish_request("qwen4", None)
        tracker.remove_slot("qwen4")
        self.assertEqual(tracker.snapshot(), [])
        # Unknown slots are ignored by every mutation.
        tracker.append_output("nope", "x", 1)
        tracker.finish_request("nope", None)
        tracker.remove_slot("nope")
        self.assertEqual(tracker.snapshot(), [])

    def test_output_buffer_stays_bounded(self):
        tracker = live.LiveTracker()
        tracker.start_request("s", "m", prompt_text="p")
        chunk = "y" * 4096
        for _ in range(8):
            tracker.append_output("s", chunk, 1000)
        # Backdate the tracked start instead of sleeping: elapsed_ms becomes
        # nonzero and the rate is defined without timing-dependent flakiness.
        tracker._slots["s"].started -= 1.0
        snap = tracker.snapshot()
        output = snap[0]["output"]
        self.assertLessEqual(len(output.encode("utf-8")), live.HARD_MAX_BYTES)
        self.assertEqual(snap[0]["tokens"], 8000)
        self.assertGreater(snap[0]["tok_per_s"], 0.0)

    def test_prompt_buffer_stays_bounded(self):
        tracker = live.LiveTracker()
        prompt = "p" * (40 * 1024)
        tracker.start_request("s", "m", prompt_text=prompt)
        snap = tracker.snapshot()
        # Tail kept, bounded by the hard byte ceiling.
        self.assertLessEqual(len(snap[0]["prompt"].encode("utf-8")),
                             live.HARD_MAX_BYTES)
        self.assertTrue(prompt.endswith(snap[0]["prompt"]))
        self.assertIn("trimmed", snap[0]["prompt_preview"])

    def test_fold_chunk_folds_text_and_token_totals(self):
        tracker = live.LiveTracker()
        tracker.start_request("s", "m")
        chunk = 'data: {"choices":[{"delta":{"content":"hi"}}]}'
        folded = tracker.fold_chunk("s", chunk, None, None)
        self.assertIsNone(folded)  # no token total on this chunk
        snap = tracker.snapshot()
        self.assertEqual(snap[0]["output"], "hi")
        # No usage total yet: one streamed piece counts as one token.
        self.assertEqual(snap[0]["tokens"], 1)

        usage_line = 'data: {"choices":[],"usage":{"completion_tokens":7}}'
        folded = tracker.fold_chunk("s", usage_line, 7, folded)
        self.assertEqual(folded, 7)
        self.assertEqual(tracker.snapshot()[0]["tokens"], 7)
        # The same total again adds nothing.
        folded = tracker.fold_chunk("s", usage_line, 7, folded)
        self.assertEqual(folded, 7)
        self.assertEqual(tracker.snapshot()[0]["tokens"], 7)
        # A chunk with neither text nor new tokens writes nothing.
        folded = tracker.fold_chunk("s", "data: [DONE]", None, folded)
        self.assertEqual(folded, 7)
        self.assertEqual(tracker.snapshot()[0]["output"], "hi")

    def test_snapshot_sorted_by_slot_and_active_only(self):
        tracker = live.LiveTracker()
        for slot in ("beta", "alpha", "gamma"):
            tracker.start_request(slot, "m")
        self.assertEqual([entry["slot"] for entry in tracker.snapshot()],
                         ["alpha", "beta", "gamma"])
        tracker.finish_request("beta", None)
        snap = tracker.snapshot()
        self.assertEqual([entry["slot"] for entry in snap],
                         ["alpha", "beta", "gamma"])
        beta = [entry for entry in snap if entry["slot"] == "beta"][0]
        self.assertTrue(beta["done"])
        self.assertFalse(beta["active"])
        self.assertEqual(beta["phase"], "done")
        tracker.remove_slot("beta")
        self.assertEqual([entry["slot"] for entry in tracker.snapshot()],
                         ["alpha", "gamma"])

    def test_done_entries_freeze_metrics_and_request_id_guards(self):
        tracker = live.LiveTracker()
        req1 = tracker.start_request("s", "m", prompt_text="first")
        tracker.append_output("s", "partial", 2)
        tracker.finish_request("s", None, request_id=req1)
        snap1 = tracker.snapshot()[0]
        self.assertTrue(snap1["done"])
        self.assertFalse(snap1["active"])
        self.assertEqual(snap1["phase"], "done")
        time.sleep(0.02)
        snap2 = tracker.snapshot()[0]
        self.assertEqual(snap2["elapsed_ms"], snap1["elapsed_ms"])
        self.assertEqual(snap2["tok_per_s"], snap1["tok_per_s"])

        # Stale request_id cannot finish or remove a newer request on the same slot.
        req2 = tracker.start_request("s", "m", prompt_text="second")
        self.assertNotEqual(req1, req2)
        tracker.finish_request("s", None, request_id=req1)
        tracker.remove_slot("s", request_id=req1)
        snap = tracker.snapshot()
        self.assertEqual(len(snap), 1)
        self.assertTrue(snap[0]["active"])
        self.assertEqual(snap[0]["prompt"], "second")
        tracker.finish_request("s", None, request_id=req2)
        self.assertTrue(tracker.snapshot()[0]["done"])

        # clear_done removes only inactive entries and keeps active ones.
        tracker.start_request("active-slot", "m", prompt_text="running")
        tracker.clear_done()
        snap = tracker.snapshot()
        self.assertEqual([entry["slot"] for entry in snap], ["active-slot"])
        self.assertTrue(snap[0]["active"])

    def test_subscribers_wake_on_changes(self):
        tracker = live.LiveTracker()
        seen = []
        # A callback takes no arguments (gw_ws only needs the wakeup).
        first = tracker.subscribe(lambda: seen.append("first"))

        def broken():
            raise RuntimeError("subscriber error")

        tracker.subscribe(broken)
        tracker.start_request("s", "m")
        self.assertEqual(seen, ["first"], "one bad subscriber must not break others")
        version_after_start = tracker.version

        tracker.unsubscribe(first)
        tracker.append_output("s", "x", 1)
        self.assertEqual(seen, ["first"], "unsubscribed callbacks are not called")
        self.assertGreater(tracker.version, version_after_start)
        # Unsubscribing an unknown callback is a no-op.
        tracker.unsubscribe(lambda: None)

    def test_concurrent_slot_tracking(self):
        # One, two, and five slots tracked at once, each with its own view.
        for count in (1, 2, 5):
            tracker = live.LiveTracker()
            for i in range(count):
                tracker.start_request("slot%d" % (i + 1), "m", prompt_text="p%d" % i)
                tracker.append_output("slot%d" % (i + 1), "out%d" % i, 1)
            snap = tracker.snapshot()
            self.assertEqual(len(snap), count)
            self.assertEqual([entry["slot"] for entry in snap],
                             ["slot%d" % (i + 1) for i in range(count)])
            for i, entry in enumerate(snap):
                self.assertEqual(entry["prompt"], "p%d" % i)
                self.assertEqual(entry["output"], "out%d" % i)

# ---------------------------------------------------------------------------
# E2E tests: the real gateway over HTTP (black-box)
# ---------------------------------------------------------------------------


class _LiveGatewayTestBase(unittest.TestCase):
    """Gateway fixture for the live-view e2e tests: fake backend, N slots,
    and an explicit dashboard.live_content setting. Mirrors the fixture in
    test_gateway_http.GatewayHTTPTest (kept separate: that class is pinned to
    the single-slot config its own tests assert)."""

    SLOT_COUNT = 5
    LIVE_CONTENT = True

    @classmethod
    def setUpClass(cls):
        cls.fake = FakeBackend().start()
        cls.port = free_port()
        cls.tmp = tempfile.mkdtemp(prefix="locaility-live-test-")
        cls.state_dir = os.path.join(cls.tmp, "state")
        cls.config_path = os.path.join(cls.tmp, "config.json")
        cfg = {
            "runtime": "static",
            "gateway": {"port": cls.port, "queue_timeout_s": 2, "max_queue": 8},
            "dashboard": {"live_content": cls.LIVE_CONTENT},
            "slots": [
                {
                    "name": "slot%d" % (i + 1),
                    "role": "general",
                    "memory_gib": 10,
                    "max_concurrency": 1,
                    "tensor_parallel_size": 1,
                }
                for i in range(cls.SLOT_COUNT)
            ],
            "models": {
                name: {"memory_gib": 8, "url": cls.fake.url, "load_delay_ms": 100}
                for name in MODELS
            },
        }
        with open(cls.config_path, "w", encoding="utf-8") as fh:
            json.dump(cfg, fh)

        env = dict(os.environ)
        env["PYTHONPATH"] = SRC_DIR + os.pathsep + env.get("PYTHONPATH", "")
        env["LOCAILITY_STATE"] = cls.state_dir
        env.pop("LOCAILITY_ADMIN_TOKEN", None)
        cls.proc = subprocess.Popen(
            [sys.executable, "-m", "locaility.gateway",
             "--config", cls.config_path, "--state-dir", cls.state_dir],
            cwd=str(REPO_ROOT), env=env,
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        )
        cls.base_url = "http://127.0.0.1:%d" % cls.port
        cls._wait_healthy()

    @classmethod
    def _wait_healthy(cls):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if cls.proc.poll() is not None:
                out = cls.proc.stdout.read() if cls.proc.stdout else ""
                raise RuntimeError("gateway exited early:\n%s" % out)
            try:
                if http_request(cls.base_url + "/health", timeout=1)[0] == 200:
                    return
            except OSError:
                pass
            time.sleep(0.1)
        raise RuntimeError("gateway not healthy within 10s")

    @classmethod
    def tearDownClass(cls):
        if cls.proc.poll() is None:
            cls.proc.terminate()
            try:
                cls.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                cls.proc.kill()
                cls.proc.wait(timeout=5)
        if cls.proc.stdout is not None:
            cls.proc.stdout.close()
        cls.fake.stop()
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def setUp(self):
        # Reset gateway state so tests are independent of order.
        http_request(self.base_url + "/admin/unload", method="POST",
                     body={"all": True})
        self.fake.clear_calls()

    # -- helpers -----------------------------------------------------------

    def get(self, path):
        return http_request(self.base_url + path)

    def chat(self, model, content, extra=None, timeout=20):
        body = {"model": model,
                "messages": [{"role": "user", "content": content}]}
        if extra:
            body.update(extra)
        return http_request(self.base_url + "/v1/chat/completions",
                            method="POST", body=body, timeout=timeout)

    def live_slots(self):
        """The slots currently shown by GET /admin/live."""
        status, _, body = self.get("/admin/live")
        self.assertEqual(status, 200, body)
        return json.loads(body)["slots"]

    def wait_until(self, predicate, timeout=5.0, interval=0.05):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if predicate():
                return True
            time.sleep(interval)
        return False

    def run_in_thread(self, fn):
        result = {}

        def target():
            try:
                result["value"] = fn()
            except Exception as exc:  # noqa: BLE001 - surfaced by the test
                result["error"] = exc

        thread = threading.Thread(target=target, daemon=True)
        thread.start()
        return thread, result


class LiveGatewayHTTPTests(_LiveGatewayTestBase):
    def test_admin_live_empty_when_idle(self):
        status, _, body = self.get("/admin/live")
        self.assertEqual(status, 200)
        data = json.loads(body)
        self.assertTrue(data["enabled"])
        self.assertEqual(data["slots"], [])

    def test_admin_live_tracks_streamed_request(self):
        marker = "STREAMMARK-58213"
        content = "sleep:400 chunkgap:250 " + marker
        thread, result = self.run_in_thread(
            lambda: self.chat("alpha", content, extra={"stream": True}))
        # The slot shows up while the stream is open. Finished non-streamed
        # requests from earlier tests may still be visible (marked done).
        self.assertTrue(self.wait_until(
            lambda: any(marker in x["prompt"] for x in self.live_slots())))
        slots = [x for x in self.live_slots() if marker in x["prompt"]]
        self.assertEqual(len(slots), 1)
        slot = slots[0]
        self.assertEqual(slot["slot"], "slot1")
        self.assertEqual(slot["model"], "alpha")
        self.assertTrue(slot["active"])
        self.assertIn(marker, slot["prompt"])
        self.assertIn(marker, slot["prompt_preview"])

        # Output accumulates while the stream runs: a prefix of the final
        # "echo: " + content, strictly shorter than it until the last piece.
        final = "echo: " + content
        saw_partial = False
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            current = [x for x in self.live_slots() if marker in x["prompt"]]
            if not current or current[0].get("done"):
                break
            output = current[0]["output"]
            self.assertLessEqual(len(output.encode("utf-8")), live.HARD_MAX_BYTES)
            if output:
                self.assertTrue(final.startswith(output), output)
                if output != final:
                    saw_partial = True
            time.sleep(0.05)
        self.assertTrue(saw_partial, "no partial output was ever visible")
        thread.join(timeout=20)
        self.assertNotIn("error", result)
        # Once the streamed request finishes, the slot stays visible (marked
        # done) instead of flashing empty between turns, until unloaded.
        self.assertTrue(self.wait_until(
            lambda: any(x.get("done") and marker in x["prompt"] for x in self.live_slots())))
        self.assertTrue(self.wait_until(
            lambda: [x for x in self.live_slots() if not x.get("done")] == []))
        status, _, _ = http_request(self.base_url + "/admin/unload", method="POST",
                                    body={"all": True})
        self.assertEqual(status, 200)
        self.assertEqual(self.live_slots(), [])

    def test_admin_live_tracks_non_streamed_request(self):
        marker = "NONSTREAMMARK-99317"
        # The backend sends its headers immediately and holds the body for
        # bodygap ms: the gateway starts tracking when the backend accepts
        # the request (response headers), so the slot is visible while the
        # reply is still in flight.
        thread, result = self.run_in_thread(
            lambda: self.chat("beta", "bodygap:800 " + marker))
        self.assertTrue(self.wait_until(lambda: self.live_slots() != []))
        slots = self.live_slots()
        self.assertEqual(len(slots), 1)
        self.assertEqual(slots[0]["model"], "beta")
        self.assertIn(marker, slots[0]["prompt"])
        thread.join(timeout=20)
        self.assertNotIn("error", result)
        # A finished non-streamed request stays visible with its final output.
        self.assertTrue(self.wait_until(
            lambda: any(x.get("done") and marker in x["prompt"] for x in self.live_slots())))
        done = [x for x in self.live_slots() if x.get("done")][0]
        self.assertIn(marker, done["output"])

    def test_admin_live_concurrent_slots(self):
        # One, two, and five concurrent requests each hold their own slot.
        for count in (1, 2, 5):
            with self.subTest(concurrent=count):
                markers = ["CONCURRENT-%d-MARK-%d" % (count, i)
                           for i in range(count)]
                threads = [
                    self.run_in_thread(
                        lambda m=marker, name=MODELS[i]: self.chat(
                            name, "sleep:200 chunkgap:250 " + m,
                            extra={"stream": True}))
                    for i, marker in enumerate(markers)
                ]
                self.assertTrue(
                    self.wait_until(lambda: len(self.live_slots()) == count,
                                    timeout=8),
                    "only %d slots ever showed up" % len(self.live_slots()))
                slots = self.live_slots()
                names = {entry["slot"] for entry in slots}
                self.assertEqual(len(names), count, "slots must be distinct")
                prompts = [entry["prompt"] for entry in slots]
                for marker in markers:
                    self.assertTrue(any(marker in p for p in prompts), prompts)
                for thread, result in threads:
                    thread.join(timeout=20)
                    self.assertNotIn("error", result)
                # Every slot is dropped once its request is done.
                self.assertTrue(
                    self.wait_until(lambda: [x for x in self.live_slots() if not x.get("done")] == [], timeout=10))

    def test_live_content_never_reaches_usage_db(self):
        stream_marker = "ZEBRASTREAM-4417"
        plain_marker = "ZEBRAPLAIN-9931"
        status, _, _ = self.chat("alpha", "sleep:300 chunkgap:150 " + stream_marker,
                                 extra={"stream": True})
        self.assertEqual(status, 200)
        status, _, _ = self.chat("beta", "sleep:300 " + plain_marker)
        self.assertEqual(status, 200)
        # The usage database exists and recorded both requests...
        db_path = os.path.join(self.state_dir, "locaility.db")
        self.assertTrue(os.path.exists(db_path))
        conn = sqlite3.connect(db_path)
        try:
            rows = conn.execute("SELECT COUNT(*) FROM usage").fetchone()[0]
        finally:
            conn.close()
        self.assertGreaterEqual(rows, 2)
        # ...but neither prompt nor output text is stored anywhere in it,
        # not even in the WAL sidecar.
        blob = b""
        for suffix in ("", "-wal", "-shm"):
            try:
                with open(db_path + suffix, "rb") as fh:
                    blob += fh.read()
            except OSError:
                pass
        for marker in (stream_marker, plain_marker):
            self.assertNotIn(marker.encode("utf-8"), blob)
            self.assertNotIn(("echo: " + marker).encode("utf-8"), blob)


class LiveDisabledGatewayHTTPTests(_LiveGatewayTestBase):
    LIVE_CONTENT = False

    def test_admin_live_denied_when_disabled(self):
        # Loopback peer, live content off: 403 with the fixed error shape.
        status, _, body = self.get("/admin/live")
        self.assertEqual(status, 403)
        self.assertEqual(json.loads(body), {
            "error": {
                "message": "live content is disabled or the caller is not allowed to see it",
                "type": "gateway",
                "code": "live_forbidden",
            }
        })

    @unittest.skipUnless(NODE, "node not installed")
    def test_ws_live_disabled_shape(self):
        # With live content off, the snapshot carries the fixed disabled
        # shape and no live pushes are ever sent, even while a request runs.
        marker = "WSDISMARK-61234"
        thread, result = self.run_in_thread(
            lambda: self.chat("alpha", "sleep:400 chunkgap:300 " + marker,
                              extra={"stream": True}))
        time.sleep(0.3)  # let the request reach the backend before connecting
        msgs = ws_collect(self.port, wait_ms=2500)
        thread.join(timeout=20)
        self.assertNotIn("error", result)
        snapshots = [m for m in msgs if m.get("type") == "snapshot"]
        self.assertTrue(snapshots, msgs)
        for snap in snapshots:
            self.assertEqual(snap.get("live"), {"enabled": False, "slots": []})
        self.assertFalse([m for m in msgs if m.get("type") == "live"], msgs)


@unittest.skipUnless(NODE, "node not installed")
class LiveWebSocketTests(_LiveGatewayTestBase):
    def test_ws_live_stream_shows_prompt_and_output(self):
        marker = "WSTREAMMARK-27182"
        content = "sleep:400 chunkgap:300 " + marker
        final = "echo: " + content
        # The request is already running when the socket connects: the initial
        # snapshot carries the live payload, and the staggered chunks push
        # live updates while the stream is open.
        thread, result = self.run_in_thread(
            lambda: self.chat("alpha", content, extra={"stream": True}))
        time.sleep(0.3)  # let the request reach the backend before connecting
        msgs = ws_collect(self.port, wait_ms=2500)
        thread.join(timeout=20)
        self.assertNotIn("error", result)

        snapshots = [m for m in msgs if m.get("type") == "snapshot"]
        self.assertTrue(snapshots, msgs)
        live_in_snap = snapshots[0].get("live")
        self.assertIsInstance(live_in_snap, dict)
        self.assertTrue(live_in_snap["enabled"])
        self.assertIsInstance(live_in_snap["slots"], list)

        live_msgs = [m for m in msgs if m.get("type") == "live"]
        self.assertTrue(live_msgs, "no live pushes were sent: %s" % msgs)
        saw_content = False
        for msg in live_msgs:
            self.assertTrue(msg["enabled"])
            for entry in msg["slots"]:
                self.assertIn(marker, entry["prompt"])
                output = entry["output"]
                if output:
                    saw_content = True
                    self.assertTrue(final.startswith(output), output)
        self.assertTrue(saw_content,
                        "no live push ever carried output: %s" % live_msgs)

    def test_ws_live_pushes_are_throttled(self):
        # The fake backend streams 4 pieces with a 200 ms gap; live pushes
        # are coalesced to at most one per 100 ms window, so a handful of
        # pushes is the upper bound a 10 Hz throttle allows.
        marker = "WSTHROTTLE-83417"
        thread, result = self.run_in_thread(
            lambda: self.chat("alpha", "sleep:300 chunkgap:200 " + marker,
                              extra={"stream": True}))
        time.sleep(0.2)
        msgs = ws_collect(self.port, wait_ms=2000)
        thread.join(timeout=20)
        self.assertNotIn("error", result)
        live_msgs = [m for m in msgs if m.get("type") == "live"]
        self.assertTrue(live_msgs, msgs)
        self.assertLessEqual(len(live_msgs), 8)


class LivePromptAndLineCapTests(unittest.TestCase):
    """Latest-message preview and the per-pane line cap (Python parity)."""

    def test_preview_is_latest_user_or_tool_message(self):
        body = json.dumps({"messages": [
            {"role": "system", "content": "You are an AI agent running in OpenCode"},
            {"role": "user", "content": "first question"},
            {"role": "assistant", "content": "answer"},
            {"role": "user", "content": "second question"},
            {"role": "assistant", "content": None, "tool_calls": [
                {"function": {"name": "read", "arguments": "{}"}}]},
            {"role": "tool", "content": "tool result text"},
        ]}).encode()
        latest, full = live.prompt_parts(body)
        self.assertEqual(latest, "tool result text")
        self.assertIn("system: You are an AI agent", full)
        self.assertIn("user: second question", full)
        tracker = live.LiveTracker()
        tracker.start_request("s", "m", prompt_text=body)
        snap = tracker.snapshot()[0]
        self.assertEqual(snap["prompt_preview"], "tool result text")
        self.assertTrue(snap["prompt"].startswith("system:"))

    def test_line_cap_trims_oldest_lines(self):
        text = "\n".join("line %d" % i for i in range(10))
        trimmed = live.trim_lines_tail(text, 4)
        self.assertEqual(trimmed, "line 6\nline 7\nline 8\nline 9")
        self.assertEqual(live.trim_lines_tail(text, 50), text)
        tracker = live.LiveTracker()
        tracker.set_max_lines(20)
        self.assertEqual(tracker.max_lines, 20)
        tracker.start_request("s", "m", prompt_text="p")
        for i in range(60):
            tracker.append_output("s", "out %d\n" % i, 1)
        out = tracker.snapshot()[0]["output"]
        self.assertEqual(len(out.splitlines()), 20)
        self.assertTrue(out.startswith("out 40\n"))
        self.assertTrue(out.endswith("out 59\n"))
        prompt = "\n".join("p %d" % i for i in range(100))
        tracker.start_request("t", "m", prompt_text=prompt)
        snap = [x for x in tracker.snapshot() if x["slot"] == "t"][0]
        self.assertEqual(len(snap["prompt"].splitlines()), 20)
        self.assertTrue(snap["prompt"].endswith("p 99"))


if __name__ == "__main__":
    unittest.main()