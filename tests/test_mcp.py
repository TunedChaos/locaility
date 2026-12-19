# tests/test_mcp.py
"""Tests for the Python backup stdio MCP server (`locaility.mcp_server`)."""

import json
import os
import shutil
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))

from locaility import mcp_server  # noqa: E402


class McpServerTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-mcp-py-")
        self.env = mock.patch.dict(os.environ, {"LOCAILITY_STATE": self.tmp})
        self.env.start()

    def tearDown(self):
        self.env.stop()
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_initialize_ping_and_tools_list(self):
        init = mcp_server.handle_request({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
        self.assertEqual(init["result"]["serverInfo"]["name"], "locaility")
        ping = mcp_server.handle_request({"jsonrpc": "2.0", "id": 2, "method": "ping"})
        self.assertEqual(ping["result"], {})
        tools = mcp_server.handle_request({"jsonrpc": "2.0", "id": 3, "method": "tools/list"})
        names = {t["name"] for t in tools["result"]["tools"]}
        self.assertIn("locaility_run", names)
        self.assertIn("locaility_ask", names)
        self.assertIsNone(mcp_server.handle_request({"jsonrpc": "2.0", "method": "notifications/initialized"}))

    def test_run_skip_usage_and_unknown_method(self):
        run_resp = mcp_server.handle_request({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {
                "name": "locaility_run",
                "arguments": {"command": [sys.executable, "-c", "print('mcp_py_ok')"], "keep_loaded": True, "nice": 0},
            },
        })
        self.assertFalse(run_resp["result"]["isError"])
        self.assertIn('"exit_code": 0', run_resp["result"]["content"][0]["text"])

        skip_resp = mcp_server.handle_request({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": {"name": "locaility_skip", "arguments": {"agent": "mcp-py", "reason": "trivial"}},
        })
        self.assertFalse(skip_resp["result"]["isError"])

        usage_resp = mcp_server.handle_request({
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": {"name": "locaility_usage", "arguments": {"days": 7}},
        })
        self.assertFalse(usage_resp["result"]["isError"])

        bogus = mcp_server.handle_request({"jsonrpc": "2.0", "id": 7, "method": "unknown/method"})
        self.assertEqual(bogus["error"]["code"], -32601)

    def _call_ask(self, arguments):
        """Invoke locaility_ask with llm_ask.main mocked; return the argv it
        would have run with."""
        captured = []

        def fake_main(argv):
            captured.extend(argv)
            return 0

        with mock.patch.object(mcp_server.llm_ask, "main", side_effect=fake_main):
            resp = mcp_server.handle_request({
                "jsonrpc": "2.0", "id": 8, "method": "tools/call",
                "params": {"name": "locaility_ask", "arguments": arguments},
            })
        self.assertFalse(resp["result"]["isError"])
        return captured

    def test_ask_tags_calling_agent(self):
        # Issue #19: an ask without a caller agent is tagged locaility-mcp.
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("LOCAILITY_AGENT", None)
            argv = self._call_ask({"model": "m", "prompt": "hi"})
        self.assertIn("--agent", argv)
        self.assertEqual(argv[argv.index("--agent") + 1], "locaility-mcp")

        # A caller-supplied agent wins.
        argv = self._call_ask({"model": "m", "prompt": "hi", "agent": "caller-x"})
        self.assertEqual(argv[argv.index("--agent") + 1], "caller-x")

        # A non-string agent falls back to the default instead of crashing.
        argv = self._call_ask({"model": "m", "prompt": "hi", "agent": 123})
        self.assertEqual(argv[argv.index("--agent") + 1], "locaility-mcp")

        # LOCAILITY_AGENT is the fallback when the caller names no agent.
        with mock.patch.dict(os.environ, {"LOCAILITY_AGENT": "env-x"}):
            argv = self._call_ask({"model": "m", "prompt": "hi"})
        self.assertEqual(argv[argv.index("--agent") + 1], "env-x")
        # ... but an explicit caller agent still beats the environment.
        with mock.patch.dict(os.environ, {"LOCAILITY_AGENT": "env-x"}):
            argv = self._call_ask({"model": "m", "prompt": "hi", "agent": "caller-y"})
        self.assertEqual(argv[argv.index("--agent") + 1], "caller-y")

    def test_ask_schema_advertises_agent(self):
        tools = mcp_server.handle_request({"jsonrpc": "2.0", "id": 9, "method": "tools/list"})
        ask = next(t for t in tools["result"]["tools"] if t["name"] == "locaility_ask")
        self.assertIn("agent", ask["inputSchema"]["properties"])

    def test_log_errors_slices_saved_log(self):
        # Issue #20: a saved log with a Rust error block and a Python traceback
        # comes back as an error slice, never the raw log.
        log = os.path.join(self.tmp, "run.log")
        with open(log, "w", encoding="utf-8") as f:
            f.write("noise line\nerror[E0308]: mismatched types\n --> src/main.rs:3:5\n"
                    "Traceback (most recent call last):\n"
                    "  File \"app.py\", line 2, in <module>\nValueError: boom\n")
        resp = mcp_server.handle_request({"jsonrpc": "2.0", "id": 10, "method": "tools/call",
                                          "params": {"name": "locaility_log_errors",
                                                     "arguments": {"path": log}}})
        self.assertFalse(resp["result"].get("isError"))
        data = json.loads(resp["result"]["content"][0]["text"])
        self.assertEqual(data["path"], log)
        self.assertGreaterEqual(data["error_lines"], 2)
        self.assertIn("error[E0308]: mismatched types", data["errors"])
        self.assertIn("ValueError: boom", data["errors"])
        self.assertNotIn("noise line", data["errors"])

    def test_log_errors_defaults_to_last_run_log(self):
        # No path argument reads <state-dir>/logs/last-run.log.
        log_dir = os.path.join(self.tmp, "logs")
        os.makedirs(log_dir, exist_ok=True)
        with open(os.path.join(log_dir, "last-run.log"), "w", encoding="utf-8") as f:
            f.write("error[E0425]: cannot find value `x`\n")
        resp = mcp_server.handle_request({"jsonrpc": "2.0", "id": 11, "method": "tools/call",
                                          "params": {"name": "locaility_log_errors",
                                                     "arguments": {}}})
        self.assertFalse(resp["result"].get("isError"))
        data = json.loads(resp["result"]["content"][0]["text"])
        self.assertEqual(data["path"], os.path.join(log_dir, "last-run.log"))
        self.assertIn("error[E0425]", data["errors"])

    def test_log_errors_missing_file_is_error(self):
        resp = mcp_server.handle_request({"jsonrpc": "2.0", "id": 12, "method": "tools/call",
                                          "params": {"name": "locaility_log_errors",
                                                     "arguments": {"path": os.path.join(self.tmp, "nope.log")}}})
        self.assertTrue(resp["result"].get("isError"))
        self.assertIn("cannot read log", resp["result"]["content"][0]["text"])

    def test_log_errors_clean_log_returns_tail(self):
        # A clean log says so and includes the last lines instead.
        log = os.path.join(self.tmp, "clean.log")
        with open(log, "w", encoding="utf-8") as f:
            f.write("   Compiling foo\n    Finished dev\n")
        resp = mcp_server.handle_request({"jsonrpc": "2.0", "id": 13, "method": "tools/call",
                                          "params": {"name": "locaility_log_errors",
                                                     "arguments": {"path": log}}})
        self.assertFalse(resp["result"].get("isError"))
        data = json.loads(resp["result"]["content"][0]["text"])
        self.assertEqual(data["error_lines"], 0)
        self.assertEqual(data["note"], "no error lines found")
        self.assertEqual(data["tail"], ["   Compiling foo", "    Finished dev"])


if __name__ == "__main__":
    unittest.main()
