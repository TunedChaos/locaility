# tests/test_events_cli.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""CLI/MCP event-wait tests (issue #34, Pass B1c): llm-use wait parsing and
one-shot/stream behavior, llm-ask --notify-url/--on-done, and the locaility_wait
MCP tool, all against a loopback mock gateway (never a real one)."""

import contextlib
import io
import json
import os
import shutil
import sys
import tempfile
import threading
import unittest
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

SRC_DIR = str(Path(__file__).resolve().parents[1] / "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from locaility import llm_ask, mcp_server, wait_client  # noqa: E402
from locaility.runtime import RuntimeFailure  # noqa: E402

_STATE = None
_SERVER = None


class _MockGateway(BaseHTTPRequestHandler):
    """Loopback stand-in: /health, /events/wait, /events (SSE), and
    /v1/chat/completions (records request headers)."""

    last_wait_query = ""
    last_chat_headers = {}

    def log_message(self, *args):
        pass

    def _json(self, code, obj):
        body = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        parsed = urllib.parse.urlparse(self.path)
        if parsed.path == "/health":
            self._json(200, {"status": "ok"})
        elif parsed.path == "/events/wait":
            _MockGateway.last_wait_query = parsed.query
            if "model=boom" in parsed.query:
                self._json(400, {"error": "bad filter"})
            elif "model=timeout" in parsed.query:
                self._json(200, {"matched": False, "immediate": True, "timeout": True,
                                 "event": None, "seq": 7})
            else:
                self._json(200, {"matched": True, "immediate": False, "timeout": False,
                                 "event": {"seq": 3, "type": "slot.open", "slot": "s1"},
                                 "seq": 3})
        elif parsed.path == "/events":
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            for ev in ({"seq": 1, "type": "slot.open", "slot": "s1"},
                       {"seq": 2, "type": "queue.drained"}):
                self.wfile.write(("data: " + json.dumps(ev) + "\n\n").encode())
            self.wfile.write(b": keepalive\n\n")  # comment frame, no data
            self.wfile.flush()
        else:
            self._json(404, {"error": "not found"})

    def do_POST(self):
        if self.path != "/v1/chat/completions":
            return self._json(404, {"error": "not found"})
        _MockGateway.last_chat_headers = dict(self.headers)
        length = int(self.headers.get("Content-Length") or 0)
        body = json.loads(self.rfile.read(length) or b"{}")
        if body.get("model") == "boom":
            return self._json(400, {"error": "model not found"})
        self._json(200, {"choices": [{"message": {"content": "mock answer"},
                                      "finish_reason": "stop"}],
                         "usage": {"prompt_tokens": 1, "completion_tokens": 2}})


def setUpModule():
    global _STATE, _SERVER
    _STATE = tempfile.mkdtemp(prefix="locaility-events-cli-")
    with open(os.path.join(_STATE, "config.json"), "w", encoding="utf-8") as f:
        json.dump({}, f)
    _SERVER = ThreadingHTTPServer(("127.0.0.1", 0), _MockGateway)
    threading.Thread(target=_SERVER.serve_forever, daemon=True).start()
    os.environ["LOCAILITY_STATE"] = _STATE
    os.environ["LOCAILITY_GATEWAY_URL"] = "http://127.0.0.1:%d" % _SERVER.server_address[1]


def tearDownModule():
    _SERVER.shutdown()
    _SERVER.server_close()
    shutil.rmtree(_STATE, ignore_errors=True)
    os.environ.pop("LOCAILITY_STATE", None)
    os.environ.pop("LOCAILITY_GATEWAY_URL", None)


def wait_opts(**over):
    opts = wait_client.parse_wait_args([])
    opts.update(over)
    return opts


class WaitParsingTests(unittest.TestCase):
    def test_parse_all_flags(self):
        opts = wait_client.parse_wait_args([
            "--for", "open,idle", "--for", "task.completed", "--model", "qwen4",
            "--slot", "s1", "--node", "n1", "--task", "t9", "--timeout", "30",
            "--since", "5", "--no-immediate", "--stream", "--json", "--on-event", "echo hi"])
        self.assertEqual(opts["types"], ["open", "idle", "task.completed"])
        self.assertEqual((opts["model"], opts["slot"], opts["node"], opts["task"]),
                         ("qwen4", "s1", "n1", "t9"))
        self.assertEqual((opts["timeout"], opts["since"], opts["on_event"]), (30.0, 5, "echo hi"))
        self.assertFalse(opts["immediate"])
        self.assertTrue(opts["stream"] and opts["json"])

    def test_help_and_bad_args(self):
        self.assertIsNone(wait_client.parse_wait_args(["--help"]))
        with self.assertRaises(RuntimeFailure):
            wait_client.parse_wait_args(["--timeout", "abc"])
        with self.assertRaises(RuntimeFailure):
            wait_client.parse_wait_args(["--bogus"])

    def test_wait_query(self):
        opts = wait_opts(types=["open", "idle"], model="qwen4", since=5, timeout=30.0, immediate=False)
        for frag in ("types=open%2Cidle", "model=qwen4", "since=5", "timeout_s=30.0", "immediate=false"):
            self.assertIn(frag, wait_client.wait_query(opts, True))
        # Stream mode (wait=False) omits the wait-only params.
        self.assertEqual(wait_client.wait_query(wait_opts(types=["open"]), False), "types=open")


def _make_hook_cmd(target_file, mode, *env_keys, sep="|"):
    """Build a cross-platform (Windows/macOS/Linux) python inline command to write
    or append environment variables to a file."""
    nl_suffix = " + '\\\\n'" if mode == "a" else ""
    keys_list = list(env_keys)
    cmd_body = (
        f"import os, sys; "
        f"open(sys.argv[1], {mode!r}, encoding='utf-8').write("
        f"{sep!r}.join(os.environ.get(k, '') for k in {keys_list!r}){nl_suffix})"
    )
    return f'"{sys.executable}" -c "{cmd_body}" "{target_file}"'


class WaitOnceTests(unittest.TestCase):
    def _run(self, argv):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = wait_client.cmd_wait(argv)
        return code, out.getvalue()

    def test_match_exit_zero_and_on_event(self):
        hook = os.path.join(_STATE, "hook.txt")
        hook_cmd = _make_hook_cmd(hook, "w", "LOCAILITY_EVENT_TYPE", "LOCAILITY_EVENT_JSON")
        code, out = self._run(["--for", "open", "--task", "t1", "--on-event", hook_cmd])
        self.assertEqual(code, 0)
        self.assertIn("matched slot.open (seq 3)", out)
        with open(hook, encoding="utf-8") as f:
            fired = f.read()
        self.assertTrue(fired.startswith("slot.open|") and '"seq": 3' in fired)

    def test_timeout_json_and_http_error(self):
        code, out = self._run(["--model", "timeout"])
        self.assertEqual((code, "timeout: no matching event (last seq 7)" in out), (124, True))
        code, out = self._run(["--model", "timeout", "--json"])
        self.assertEqual((code, json.loads(out)["matched"]), (124, False))
        self.assertEqual(self._run(["--model", "boom"])[0], 2)

    def test_wait_query_reaches_gateway(self):
        self._run(["--for", "drained", "--node", "n2", "--no-immediate"])
        # Aliases pass through verbatim; the gateway resolves them server-side.
        for frag in ("types=drained", "node=n2", "immediate=false"):
            self.assertIn(frag, _MockGateway.last_wait_query)


class WaitStreamTests(unittest.TestCase):
    def test_stream_prints_events_and_fires_hook(self):
        hook = os.path.join(_STATE, "stream.txt")
        hook_cmd = _make_hook_cmd(hook, "a", "LOCAILITY_EVENT_TYPE")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = wait_client.cmd_wait(["--stream", "--on-event", hook_cmd])
        self.assertEqual(code, 0)
        lines = [json.loads(line) for line in out.getvalue().splitlines()]
        self.assertEqual([e["type"] for e in lines], ["slot.open", "queue.drained"])
        with open(hook, encoding="utf-8") as f:
            self.assertEqual(f.read().split(), ["slot.open", "queue.drained"])

    def test_frame_without_data_is_skipped(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            wait_client.handle_sse_frame(": keepalive", wait_opts())
        self.assertEqual(out.getvalue(), "")


class LlmAskCallbackTests(unittest.TestCase):
    def sent_headers(self):
        """Last chat-completions request headers, lowercased (urllib capitalizes)."""
        return {k.lower(): v for k, v in _MockGateway.last_chat_headers.items()}

    def test_notify_url_header_only_with_gateway(self):
        session = llm_ask.Session("test-agent")
        self.assertTrue(session.gateway)  # mock /health answers ok
        session.notify_url = "http://192.0.2.10/hook"  # TEST-NET-1, never routable
        session.ask("qwen4-test", None, "hi", 64, None, False, None)
        self.assertEqual(self.sent_headers().get("x-locaility-callback-url"),
                         "http://192.0.2.10/hook")
        llm_ask.Session("test-agent").ask("qwen4-test", None, "hi", 64, None, False, None)
        self.assertNotIn("x-locaility-callback-url", self.sent_headers())

    def test_on_done_env_on_success_and_failure(self):
        hook_file = os.path.join(_STATE, "done.txt")
        hook = _make_hook_cmd(hook_file, "w", "LOCAILITY_TASK_STATUS", "LOCAILITY_MODEL", "LOCAILITY_TASK_ID")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = llm_ask.main(["qwen4-test", "--on-done", hook, "hello"])
        self.assertEqual((code, "mock answer" in out.getvalue()), (0, True))
        with open(hook_file, encoding="utf-8") as f:
            status, model, task_id = f.read().split("|")
        self.assertEqual((status, model), ("ok", "qwen4-test"))
        self.assertTrue(task_id.startswith("ask-"))
        # Failing run: hook still fires, exit code unchanged.
        with contextlib.redirect_stdout(out):
            code = llm_ask.main(["boom", "--on-done", hook, "hello"])
        with open(hook_file, encoding="utf-8") as f:
            self.assertEqual((code, f.read().split("|")[0]), (4, "error"))


class McpWaitToolTests(unittest.TestCase):
    def test_tool_schema(self):
        tool = next(t for t in mcp_server.TOOLS if t["name"] == "locaility_wait")
        self.assertEqual(set(tool["inputSchema"]["properties"]),
                         {"for", "types", "model", "slot", "node", "task_id", "since",
                          "timeout_s", "immediate"})

    def test_dispatch_sends_events_wait(self):
        resp = mcp_server._call_tool("locaility_wait", {"for": ["task.completed"], "timeout_s": 2})
        self.assertFalse(resp["isError"])
        self.assertTrue(json.loads(resp["content"][0]["text"])["matched"])
        for frag in ("types=task.completed", "timeout_s=2.0", "immediate=true"):
            self.assertIn(frag, _MockGateway.last_wait_query)
        # `types` as a comma string is equivalent to `for` as an array.
        resp = mcp_server._call_tool("locaility_wait", {"types": "open,idle", "immediate": False})
        self.assertFalse(resp["isError"])
        self.assertIn("types=open%2Cidle", _MockGateway.last_wait_query)