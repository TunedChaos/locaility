# tests/test_mcp.py
"""Tests for the Python backup stdio MCP server (`locaility.mcp_server`)."""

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


if __name__ == "__main__":
    unittest.main()
