# tests/test_gateway_http.py
"""Black-box conformance tests for the locaility gateway (spec section 8).

Starts tests/fake_backend.py as an OpenAI-compatible server, writes a
"static" runtime config pointing at it, starts the gateway under test as
a subprocess, and exercises the HTTP API with urllib only.

The gateway under test is chosen by environment:
- LOCAILITY_GATEWAY_CMD: command to run, with {config} and {state} substituted.
- LOCAILITY_GATEWAY_URL: base URL to test instead of the config's port.

Run with:  python3 -m unittest tests.test_gateway_http -v
"""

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
import urllib.request
from pathlib import Path

SRC_DIR = str(Path(__file__).resolve().parents[1] / "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from tests.fake_backend import FakeBackend  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[1]


def free_port():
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
                return resp.status, resp.headers, resp.read()  # case-insensitive lookups
        except urllib.error.HTTPError as exc:
            body = exc.read()
            exc.close()
            return exc.code, exc.headers, body
        except (ConnectionResetError, ConnectionAbortedError):
            if attempt < 2:
                time.sleep(0.05 * (attempt + 1))
                continue
            raise


class GatewayHTTPTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.fake = FakeBackend().start()
        cls.port = free_port()
        cls.tmp = tempfile.mkdtemp(prefix="locaility-gw-test-")
        cls.state_dir = os.path.join(cls.tmp, "state")
        cls.config_path = os.path.join(cls.tmp, "config.json")
        cfg = {
            "runtime": "static",
            "gateway": {
                "port": cls.port,
                "queue_timeout_s": 2,
                "max_queue": 3,
            },
            "slots": [
                {
                    "name": "slot1",
                    "role": "general",
                    "memory_gib": 10,
                    "max_concurrency": 1,
                    "tensor_parallel_size": 1,
                }
            ],
            "models": {
                "alpha": {"memory_gib": 8, "url": cls.fake.url, "load_delay_ms": 200},
                "beta": {"memory_gib": 8, "url": cls.fake.url, "load_delay_ms": 200},
                "huge": {"memory_gib": 99, "url": cls.fake.url},
                "broken": {"memory_gib": 4, "url": cls.fake.url, "fail_load": True},
            },
        }
        with open(cls.config_path, "w", encoding="utf-8") as fh:
            json.dump(cfg, fh)

        env = dict(os.environ)
        env["PYTHONPATH"] = SRC_DIR + os.pathsep + env.get("PYTHONPATH", "")
        env["LOCAILITY_STATE"] = cls.state_dir
        cmd_env = os.environ.get("LOCAILITY_GATEWAY_CMD")
        if cmd_env:
            # posix=False on Windows so backslashes in the temp config/state paths survive.
            cmd = shlex.split(cmd_env.format(config=cls.config_path, state=cls.state_dir),
                              posix=sys.platform != "win32")
        else:
            cmd = [
                sys.executable, "-m", "locaility.gateway",
                "--config", cls.config_path,
                "--state-dir", cls.state_dir,
            ]
        cls.proc = subprocess.Popen(
            cmd,
            cwd=str(REPO_ROOT),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        cls.base_url = os.environ.get("LOCAILITY_GATEWAY_URL") or "http://127.0.0.1:%d" % cls.port
        cls._wait_healthy()

    @classmethod
    def _wait_healthy(cls):
        deadline = time.monotonic() + 10
        last = None
        while time.monotonic() < deadline:
            if cls.proc.poll() is not None:
                out = cls.proc.stdout.read() if cls.proc.stdout else ""
                raise RuntimeError("gateway exited early:\n%s" % out)
            try:
                status, _, body = http_request(cls.base_url + "/health", timeout=1)
                if status == 200:
                    return
                last = "status %s" % status
            except OSError as exc:
                last = str(exc)
            time.sleep(0.1)
        raise RuntimeError("gateway not healthy within 10s (last: %s)" % last)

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
        http_request(self.base_url + "/admin/unload", method="POST", body={"all": True})
        self.fake.clear_calls()

    # -- helpers -----------------------------------------------------------

    def url(self, path):
        return self.base_url + path

    def get(self, path, **kwargs):
        return http_request(self.url(path), **kwargs)

    def post(self, path, body=None, raw=None, headers=None):
        return http_request(
            self.url(path), method="POST", body=raw if raw is not None else body,
            headers=headers,
        )

    def chat(self, model, content, extra=None, headers=None, timeout=10):
        body = {
            "model": model,
            "messages": [{"role": "user", "content": content}],
        }
        if extra:
            body.update(extra)
        return http_request(
            self.url("/v1/chat/completions"),
            method="POST",
            body=body,
            headers=headers,
            timeout=timeout,
        )

    def call_contents(self, model=None):
        with self.fake._lock:
            calls = list(self.fake.calls)
        if model is None:
            return [content for _, _, content in calls]
        return [content for _, m, content in calls if m == model]

    def health(self):
        status, _, body = self.get("/health")
        self.assertEqual(status, 200)
        return json.loads(body)

    def wait_until(self, predicate, timeout=5.0, interval=0.02):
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

    # -- tests ---------------------------------------------------------------

    def test_health(self):
        status, _, body = self.get("/health")
        self.assertEqual(status, 200)
        data = json.loads(body)
        self.assertEqual(data["status"], "ok")
        self.assertEqual(data["slots"], 1)
        self.assertEqual(data["queued"], 0)
        self.assertEqual(data["running"], 0)
        self.assertEqual(data["idle_timeout_s"], 900)
        self.assertEqual(data["nodes"], 0)
        self.assertIn("version", data)

    def test_health_running_and_queued(self):
        # queued counts waiting requests only, running counts in-flight ones.
        # One request in flight on the single-concurrency slot ("bodygap"
        # keeps the fake backend's reply open while the slot is busy).
        first, first_result = self.run_in_thread(
            lambda: self.chat("alpha", "bodygap:1200"))
        self.assertTrue(
            self.wait_until(lambda: self.health()["running"] == 1),
            "first request never reached the slot",
        )
        health = self.health()
        self.assertEqual(health["running"], 1)
        self.assertEqual(health["queued"], 0)

        # A second request waits for the busy slot: running stays 1, queued 1.
        second, second_result = self.run_in_thread(
            lambda: self.chat("alpha", "second request"))
        self.assertTrue(
            self.wait_until(lambda: self.health()["queued"] == 1),
            "second request never queued",
        )
        health = self.health()
        self.assertEqual(health["running"], 1)
        self.assertEqual(health["queued"], 1)

        # Both finish successfully: nothing in flight, nothing waiting.
        first.join(timeout=10)
        second.join(timeout=10)
        self.assertNotIn("error", first_result)
        self.assertNotIn("error", second_result)
        health = self.health()
        self.assertEqual(health["running"], 0)
        self.assertEqual(health["queued"], 0)

    def test_models_lists_all(self):
        status, _, body = self.get("/v1/models")
        self.assertEqual(status, 200)
        data = json.loads(body)
        self.assertEqual(data["object"], "list")
        ids = {item["id"] for item in data["data"]}
        self.assertEqual(ids, {"alpha", "beta", "huge", "broken"})
        for item in data["data"]:
            self.assertEqual(item["object"], "model")
            self.assertEqual(item["owned_by"], "local")
            self.assertIn("loaded", item)
            self.assertIsInstance(item["loaded"], bool)
            self.assertIn("slot", item)

    def test_unknown_model_404(self):
        status, _, body = self.chat("nosuch", "hi")
        self.assertEqual(status, 404)
        self.assertEqual(json.loads(body)["error"]["code"], "model_not_found")

    def test_bad_json_400(self):
        status, _, _ = self.post(
            "/v1/chat/completions", raw=b"{not json",
        )
        self.assertEqual(status, 400)
        status, _, body = self.post("/v1/chat/completions", body={"messages": []})
        self.assertEqual(status, 400)
        self.assertEqual(json.loads(body)["error"]["code"], "invalid_request")

    def test_too_large_413(self):
        status, _, body = self.chat("huge", "hi")
        self.assertEqual(status, 413)
        self.assertEqual(json.loads(body)["error"]["code"], "model_too_large")

    def test_proxy_chat_returns_backend_body_and_slot_header(self):
        status, headers, body = self.chat("alpha", "hello world")
        self.assertEqual(status, 200)
        data = json.loads(body)
        self.assertEqual(data["choices"][0]["message"]["content"], "echo: hello world")
        self.assertEqual(data["model"], "alpha")
        self.assertEqual(headers.get("X-LOCAILITY-Slot"), "slot1")
        self.assertGreaterEqual(int(headers.get("X-LOCAILITY-Queue-Ms", "-1")), 0)
        self.assertEqual(self.call_contents("alpha"), ["hello world"])

    def test_stream_passthrough(self):
        status, headers, body = self.chat(
            "alpha", "stream me", extra={"stream": True},
        )
        self.assertEqual(status, 200)
        self.assertIn("text/event-stream", headers.get("Content-Type", ""))
        text = body.decode("utf-8")
        self.assertTrue(text.rstrip().endswith("data: [DONE]"))
        self.assertGreaterEqual(text.count("data: "), 4)  # 3 chunks + usage + [DONE]
        self.assertIn('"usage"', text)

    def test_fifo_under_cap_one(self):
        threads = []
        thread, result = self.run_in_thread(lambda: self.chat("alpha", "sleep:300 one"))
        threads.append((thread, result))
        time.sleep(0.03)
        thread, result = self.run_in_thread(lambda: self.chat("alpha", "two"))
        threads.append((thread, result))
        time.sleep(0.03)
        thread, result = self.run_in_thread(lambda: self.chat("alpha", "three"))
        threads.append((thread, result))
        for thread, _ in threads:
            thread.join(timeout=10)
        for _, result in threads:
            self.assertNotIn("error", result)
        self.assertEqual(
            self.call_contents("alpha"), ["sleep:300 one", "two", "three"]
        )

    def test_swap_waits_for_idle(self):
        thread_a, result_a = self.run_in_thread(lambda: self.chat("alpha", "sleep:500"))
        time.sleep(0.05)
        thread_b, result_b = self.run_in_thread(lambda: self.chat("beta", "after"))
        thread_a.join(timeout=10)
        thread_b.join(timeout=10)
        self.assertNotIn("error", result_a)
        self.assertNotIn("error", result_b)
        calls = [c for c in self.fake.snapshot_calls() if c[1] in ("alpha", "beta")]
        alpha_times = [t for t, m, _ in calls if m == "alpha"]
        beta_times = [t for t, m, _ in calls if m == "beta"]
        self.assertEqual(len(alpha_times), 1)
        self.assertEqual(len(beta_times), 1)
        # The fake records after its sleep, so beta started only after
        # alpha's (sleeping) call had finished.
        self.assertGreater(beta_times[0], alpha_times[0])
        status, _, body = self.get("/admin/slots")
        slots = json.loads(body)["slots"]
        self.assertEqual(len(slots), 1)
        self.assertEqual(slots[0]["model"], "beta")
        self.assertEqual(slots[0]["state"], "ready")

    def test_queue_full_429(self):
        busy_thread, _ = self.run_in_thread(lambda: self.chat("alpha", "sleep:1500"))
        self.assertTrue(
            self.wait_until(lambda: self._in_flight("alpha") >= 1),
            "alpha request never reached the backend",
        )
        fillers = [
            self.run_in_thread(lambda i=i: self.chat("alpha", "filler %d" % i))
            for i in range(3)
        ]
        self.assertTrue(
            self.wait_until(lambda: self._waiting("alpha") >= 3),
            "queue never filled up",
        )
        status, headers, body = self.chat("alpha", "one too many")
        self.assertEqual(status, 429)
        self.assertEqual(json.loads(body)["error"]["code"], "queue_full")
        self.assertIn("Retry-After", headers)
        busy_thread.join(timeout=10)
        for thread, _ in fillers:
            thread.join(timeout=10)

    def test_queue_timeout_503(self):
        busy_thread, _ = self.run_in_thread(lambda: self.chat("alpha", "sleep:3000"))
        self.assertTrue(
            self.wait_until(lambda: self._in_flight("alpha") >= 1),
            "alpha request never reached the backend",
        )
        started = time.monotonic()
        status, headers, body = self.chat("alpha", "impatient")
        elapsed = time.monotonic() - started
        self.assertEqual(status, 503)
        self.assertEqual(json.loads(body)["error"]["code"], "queue_timeout")
        self.assertIn("Retry-After", headers)
        self.assertGreaterEqual(elapsed, 1.5)
        self.assertLess(elapsed, 4.0)
        busy_thread.join(timeout=10)

    def test_load_failure_502(self):
        status, _, body = self.chat("broken", "hi")
        self.assertEqual(status, 502)
        self.assertEqual(json.loads(body)["error"]["code"], "backend_error")
        # spec 5.6: the next request for the model tries again (and fails).
        status, _, _ = self.chat("broken", "hi")
        self.assertEqual(status, 502)

    def test_reload_picks_up_new_model(self):
        with open(self.config_path, encoding="utf-8") as fh:
            original = fh.read()
        cfg = json.loads(original)
        cfg["models"]["gamma"] = {"memory_gib": 4, "url": self.fake.url}
        try:
            with open(self.config_path, "w", encoding="utf-8") as fh:
                json.dump(cfg, fh)
            status, _, body = self.post("/admin/reload", {})
            self.assertEqual(status, 200)
            self.assertIn("gamma", json.loads(body)["added"])
            status, _, body = self.chat("gamma", "hello after reload")
            self.assertEqual(status, 200)
        finally:
            with open(self.config_path, "w", encoding="utf-8") as fh:
                fh.write(original)
            self.post("/admin/reload", {})
        status, _, body = self.get("/v1/models")
        self.assertNotIn("gamma", [m["id"] for m in json.loads(body)["data"]])

    def test_usage_logged(self):
        status, _, _ = self.chat(
            "alpha", "count my tokens please",
            headers={"X-LOCAILITY-Agent": "tester", "X-LOCAILITY-Tag": "t1"},
        )
        self.assertEqual(status, 200)
        status, _, body = self.get("/admin/usage?group_by=agent")
        self.assertEqual(status, 200)
        data = json.loads(body)
        groups = {g["key"]: g for g in data["groups"]}
        self.assertIn("tester", groups)
        self.assertGreater(groups["tester"]["prompt_tokens"], 0)
        self.assertEqual(groups["tester"]["requests"], 1)

    def test_skip_record(self):
        status, _, body = self.get("/admin/usage")
        before = json.loads(body)["skipped"]
        status, _, _ = self.post(
            "/admin/usage/skip",
            body={"agent": "tester", "tag": "t2", "reason": "sent to cloud on purpose"},
        )
        self.assertEqual(status, 201)
        status, _, body = self.get("/admin/usage")
        after = json.loads(body)["skipped"]
        self.assertEqual(after, before + 1)

    def test_usage_cloud_record(self):
        # POST /admin/usage/cloud records cloud-side usage per task (issue #18).
        status, _, body = self.get("/admin/usage")
        before = json.loads(body)
        status, _, body = self.post(
            "/admin/usage/cloud",
            body={
                "agent": "cloud-reviewer", "task_id": "task-cloud-1",
                "tokens_in": 1000, "tokens_out": 500, "cached_tokens": 400,
                "model": "gpt-cloud", "tag": "review", "reason": "final pass",
            },
        )
        self.assertEqual(status, 201)
        rec = json.loads(body)["recorded"]
        self.assertEqual(rec["agent"], "cloud-reviewer")
        self.assertEqual(rec["task_id"], "task-cloud-1")
        self.assertEqual(rec["tokens_in"], 1000)
        self.assertEqual(rec["tokens_out"], 500)
        self.assertEqual(rec["cached_tokens"], 400)
        self.assertEqual(rec["model"], "gpt-cloud")
        self.assertEqual(rec["reason"], "final pass")

        # cached_tokens is clamped to tokens_in to keep rows honest.
        status, _, body = self.post(
            "/admin/usage/cloud",
            body={"task_id": "task-cloud-2", "tokens_in": 100, "tokens_out": 10,
                  "cached_tokens": 5000},
        )
        self.assertEqual(status, 201)
        self.assertEqual(json.loads(body)["recorded"]["cached_tokens"], 100)

        # Required fields are enforced.
        status, _, _ = self.post("/admin/usage/cloud", body={"task_id": "x"})
        self.assertEqual(status, 400)
        status, _, _ = self.post(
            "/admin/usage/cloud", body={"tokens_in": 5, "tokens_out": 5}
        )
        self.assertEqual(status, 400)

        # The report reflects recorded cloud usage alongside local tokens.
        status, _, body = self.get("/admin/usage")
        after = json.loads(body)
        self.assertEqual(after["cloud_requests"], before["cloud_requests"] + 2)
        self.assertEqual(after["cloud_tokens_in"], before["cloud_tokens_in"] + 1100)
        self.assertEqual(after["cloud_tokens_out"], before["cloud_tokens_out"] + 510)
        self.assertEqual(after["cloud_cached_tokens"], before["cloud_cached_tokens"] + 500)
        self.assertTrue(after["is_estimate"])

    def test_admin_load_unload(self):
        status, _, body = self.post("/admin/load", body={"model": "beta"})
        self.assertEqual(status, 200)
        entry = json.loads(body)
        self.assertEqual(entry["model"], "beta")
        self.assertEqual(entry["state"], "ready")
        status, _, body = self.get("/admin/slots")
        slots = json.loads(body)["slots"]
        self.assertEqual(slots[0]["model"], "beta")
        self.assertEqual(slots[0]["state"], "ready")
        status, _, _ = self.post("/admin/unload", body={"all": True})
        self.assertEqual(status, 200)
        status, _, body = self.get("/admin/slots")
        for slot in json.loads(body)["slots"]:
            self.assertIsNone(slot["model"])
            self.assertEqual(slot["state"], "empty")

    def test_anthropic_messages_buffered_and_stream(self):
        status, headers, body = self.post(
            "/v1/messages",
            body={
                "model": "alpha",
                "system": "be brief",
                "max_tokens": 64,
                "messages": [{"role": "user", "content": "hello claude adapter"}],
            },
            headers={"X-LOCAILITY-Agent": "claude-code"},
        )
        self.assertEqual(status, 200, body)
        self.assertEqual(headers.get("X-LOCAILITY-Model"), "alpha")
        data = json.loads(body)
        self.assertEqual(data["type"], "message")
        self.assertEqual(data["role"], "assistant")
        self.assertEqual(data["stop_reason"], "end_turn")
        self.assertTrue(any(b.get("type") == "text" and "echo: hello claude adapter" in b.get("text", "") for b in data["content"]))
        self.assertGreater(data["usage"]["output_tokens"], 0)

        status, _, sbody = self.post(
            "/v1/messages",
            body={
                "model": "alpha",
                "max_tokens": 64,
                "stream": True,
                "messages": [{"role": "user", "content": "stream anthropic"}],
            },
        )
        self.assertEqual(status, 200, sbody)
        text = sbody.decode("utf-8", "replace")
        self.assertIn("event: message_start", text)
        self.assertIn("event: content_block_delta", text)
        self.assertIn("event: message_stop", text)

        _, _, ubody = self.get("/admin/usage?group_by=agent")
        groups = {g["key"]: g for g in json.loads(ubody)["groups"]}
        self.assertIn("claude-code", groups)

    def test_openai_responses_buffered_and_stream(self):
        status, headers, body = self.post(
            "/v1/responses",
            body={
                "model": "alpha",
                "instructions": "be concise",
                "input": "hello responses api",
            },
            headers={"X-LOCAILITY-Agent": "codex-cli"},
        )
        self.assertEqual(status, 200, body)
        self.assertEqual(headers.get("X-LOCAILITY-Model"), "alpha")
        data = json.loads(body)
        self.assertEqual(data["object"], "response")
        self.assertEqual(data["status"], "completed")
        self.assertIn("echo: hello responses api", data["output_text"])
        self.assertGreater(data["usage"]["total_tokens"], 0)

        status, _, sbody = self.post(
            "/v1/responses",
            body={
                "model": "alpha",
                "input": "stream responses",
                "stream": True,
            },
        )
        self.assertEqual(status, 200, sbody)
        text = sbody.decode("utf-8", "replace")
        self.assertIn("response.created", text)
        self.assertIn("response.output_text.delta", text)
        self.assertIn("response.completed", text)

        _, _, ubody = self.get("/admin/usage?group_by=agent")
        groups = {g["key"]: g for g in json.loads(ubody)["groups"]}
        self.assertIn("codex-cli", groups)

    def test_secret_guard_dashboard_and_usage_roi(self):
        fake_key = "sk-proj-" + ("AbCdEf123456" * 3)
        status, headers, _ = self.chat("alpha", f"my key is {fake_key}")
        self.assertEqual(status, 200)
        self.assertEqual(headers.get("X-LOCAILITY-Secrets-Redacted"), "1")
        forwarded = self.call_contents("alpha")[-1]
        self.assertIn("[REDACTED:OPENAI_KEY]", forwarded)
        self.assertNotIn(fake_key, forwarded)

        with open(self.config_path, encoding="utf-8") as fh:
            orig = fh.read()
        cfg = json.loads(orig)
        cfg["gateway"]["secret_guard"] = "block"
        try:
            with open(self.config_path, "w", encoding="utf-8") as fh:
                json.dump(cfg, fh)
            self.post("/admin/reload", {})
            bstatus, _, bbody = self.chat("alpha", f"blocked {fake_key}")
            self.assertEqual(bstatus, 400)
            self.assertEqual(json.loads(bbody)["error"]["code"], "secret_detected")
            self.assertNotIn(fake_key, bbody.decode("utf-8", "replace"))
        finally:
            with open(self.config_path, "w", encoding="utf-8") as fh:
                fh.write(orig)
            self.post("/admin/reload", {})

        dstatus, dheaders, dbody = self.get("/dashboard")
        self.assertEqual(dstatus, 200)
        self.assertIn("text/html", dheaders.get("Content-Type", ""))
        html = dbody.decode("utf-8", "replace")
        self.assertIn("locaility", html.lower())
        self.assertNotIn("https://cdn.", html)

        ustatus, _, ubody = self.get("/admin/usage")
        self.assertEqual(ustatus, 200)
        usage = json.loads(ubody)
        for field in ("prompt_tokens", "completion_tokens", "new_prompt_tokens",
                      "cached_prompt_tokens", "avg_tok_s", "warm_hit_pct",
                      "est_cloud_saved_usd", "is_estimate", "cloud_requests",
                      "cloud_tokens_in", "cloud_tokens_out", "cloud_cached_tokens"):
            self.assertIn(field, usage)

    def test_thought_signature_sanitization_and_opt_out(self):
        # Issue #40: foreign provider reasoning/thought signature material is
        # stripped before the body reaches a backend, on every proxied
        # endpoint, and gateway.sanitize_thought_signatures=false forwards
        # bodies unchanged.
        sig_keys = ("thought_signature", "thoughtSignature", "thought_signatures",
                    "thoughtSignatures", "reasoning_signature", "reasoningSignature",
                    "encrypted_reasoning", "encryptedReasoning", "signature",
                    "encrypted_content", "encryptedContent")

        def deep_keys(obj, out):
            if isinstance(obj, dict):
                for key, val in obj.items():
                    out.append(key)
                    deep_keys(val, out)
            elif isinstance(obj, list):
                for item in obj:
                    deep_keys(item, out)

        def forwarded_keys(index):
            keys = []
            deep_keys(self.fake.snapshot_bodies()[index], keys)
            return keys

        # (a) chat completions: opaque keys and the emptied wrapper go, plain
        # text and tool call structure stay.
        status, _, body = self.post(
            "/v1/chat/completions",
            body={
                "model": "alpha",
                "messages": [
                    {"role": "user", "content": "hi"},
                    {"role": "assistant", "content": "calling",
                     "thought_signature": "msg-sig",
                     "tool_calls": [{"id": "c1", "type": "function",
                                     "function": {"name": "get_weather",
                                                  "arguments": "{}"}}],
                     "extra_content": {"google": {"thought_signature": "sig"}}},
                    {"role": "tool", "tool_call_id": "c1", "content": "ok"},
                ],
                "thoughtSignature": "top-sig",
            },
        )
        self.assertEqual(status, 200, body)
        last = self.fake.snapshot_bodies()[-1]
        for key in sig_keys:
            self.assertNotIn(key, forwarded_keys(-1))
        assistant = last["messages"][1]
        self.assertEqual(assistant["content"], "calling")
        self.assertEqual(assistant["tool_calls"][0]["function"]["name"], "get_weather")
        self.assertNotIn("extra_content", assistant)
        self.assertNotIn("thoughtSignature", last)

        # (b) anthropic messages: thinking and redacted_thinking blocks never
        # reach the backend; only the plain text is translated.
        status, _, body = self.post(
            "/v1/messages",
            body={
                "model": "alpha",
                "max_tokens": 64,
                "messages": [{"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "inner", "signature": "s"},
                    {"type": "redacted_thinking", "data": "opaque"},
                    {"type": "text", "text": "answer"},
                ]}],
            },
        )
        self.assertEqual(status, 200, body)
        last = self.fake.snapshot_bodies()[-1]
        self.assertEqual(last["messages"][0]["content"], "answer")
        for key in sig_keys:
            self.assertNotIn(key, forwarded_keys(-1))
        text = json.dumps(last)
        self.assertNotIn("inner", text)
        self.assertNotIn("opaque", text)

        # (c) responses: reasoning items (with or without readable summary)
        # and their encrypted content never reach the backend.
        status, _, body = self.post(
            "/v1/responses",
            body={
                "model": "alpha",
                "input": [
                    {"type": "reasoning", "id": "r1", "encrypted_content": "blob"},
                    {"type": "reasoning", "id": "r2",
                     "summary": [{"type": "summary_text", "text": "plan"}],
                     "encrypted_content": "blob2"},
                    {"type": "message", "role": "user", "content": "hi responses"},
                ],
            },
        )
        self.assertEqual(status, 200, body)
        last = self.fake.snapshot_bodies()[-1]
        self.assertEqual(
            [m for m in last["messages"] if m.get("role") == "user"],
            [{"role": "user", "content": "hi responses"}],
        )
        for key in sig_keys:
            self.assertNotIn(key, forwarded_keys(-1))
        text = json.dumps(last)
        self.assertNotIn("blob", text)
        self.assertNotIn("plan", text)

        # (d) opt out: sanitize_thought_signatures=false forwards bodies
        # unchanged, signature material and all.
        with open(self.config_path, encoding="utf-8") as fh:
            orig = fh.read()
        cfg = json.loads(orig)
        cfg["gateway"]["sanitize_thought_signatures"] = False
        try:
            with open(self.config_path, "w", encoding="utf-8") as fh:
                json.dump(cfg, fh)
            self.post("/admin/reload", {})
            status, _, body = self.post(
                "/v1/chat/completions",
                body={
                    "model": "alpha",
                    "messages": [{"role": "assistant", "content": "kept",
                                  "thought_signature": "msg-sig"}],
                },
            )
            self.assertEqual(status, 200, body)
            last = self.fake.snapshot_bodies()[-1]
            self.assertEqual(last["messages"][0]["thought_signature"], "msg-sig")
        finally:
            with open(self.config_path, "w", encoding="utf-8") as fh:
                fh.write(orig)
            self.post("/admin/reload", {})

    # -- internals -----------------------------------------------------------

    def _queue_stat(self, model, key):
        status, _, body = self.get("/admin/queue")
        if status != 200:
            return -1
        return json.loads(body)["models"].get(model, {}).get(key, 0)

    def _in_flight(self, model):
        return self._queue_stat(model, "in_flight")

    def _waiting(self, model):
        return self._queue_stat(model, "waiting")


if __name__ == "__main__":
    unittest.main()